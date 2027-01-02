//! The capability seams: what can be replaced, and the face a consumer sees.
//!
//! Each seam is three roles — a **definition** (here), one or more **providers**
//! (plugins that fill the slot), and **consumers** (plugins that read it). No
//! consumer names an implementation, which is why swapping a provider changes the
//! product without touching anything that uses it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use atomcode_capabilities::codeintel::CodeIndex;
use atomcode_capabilities::mcp::McpRegistry;
use atomcode_capabilities::skills::SkillRegistry;
use atomcode_kernel::provider::LlmProvider;
use atomcode_kernel::tool::{Tool, ToolDef};
use atomcode_plexus::{plexus_service, Context};

use crate::agent::{Agent, Agents};
pub use crate::model_source::{cheapest, choices, delegatable, Chose, ModelInfo, Models};
use crate::session::{LoggedEvent, SessionLog, SessionProjections};
pub use atomcode_capabilities::tools::Opener;
pub use atomcode_capabilities::world::{FileSystem, Shell};

/// Host policy may require a fresh answer even for calls that would otherwise
/// be covered by session grants. The execution path owns binding it to the call.
pub trait CallReview: Send + Sync {
    fn reason(
        &self,
        cwd: &std::path::Path,
        tool: &dyn atomcode_kernel::tool::Tool,
    ) -> Option<String>;
}
plexus_service!(CallReviewSvc => dyn CallReview, "call-review", Seam, "Host policy for one-time approval of individual calls");

plexus_service!(ProductDirsSvc => atomcode_capabilities::ProductDirs, "product-dirs", Core, "Where the product keeps its data: the user tree and the per-project dir");
plexus_service!(TurnRequestsSvc => TurnRequests, "turn-requests", Core, "Per-turn provider invocation accounting for the owning agent");

/// Optional product-owned context for an existing member report. The key identifies
/// the work covered, so a progress report cannot suppress a later, changed handoff.
pub struct MemberReportNote {
    pub key: String,
    pub text: String,
}

pub type MemberReportNoteFn = dyn Fn(&Agent, &Agent) -> Option<MemberReportNote> + Send + Sync;
plexus_service!(MemberReportNoteSvc => MemberReportNoteFn, "member-report-note", Seam, "Product context accompanying a team member's report");

/// Counts calls at the chat_stream boundary, including harness retries. Transport
/// retries internal to an adapter and side calls such as compaction are separate.
pub struct TurnRequests {
    pub session: String,
    pub limit: u32,
    state: std::sync::Mutex<RequestCount>,
}

#[derive(Default)]
struct RequestCount {
    turn: u64,
    calls: u64,
    closing_round: Option<u32>,
    limited: bool,
}

impl TurnRequests {
    pub fn new(session: String, limit: u32) -> Self {
        Self {
            session,
            limit,
            state: Default::default(),
        }
    }

    pub fn count(&self, turn: u64) -> u64 {
        let state = self.state.lock().expect("turn requests poisoned");
        if state.turn == turn {
            state.calls
        } else {
            0
        }
    }

    pub(crate) fn exhausted(&self, turn: u64) -> bool {
        self.limit > 0 && self.count(turn) >= u64::from(self.limit)
    }

    pub(crate) fn limited(&self, turn: u64) -> bool {
        let state = self.state.lock().expect("turn requests poisoned");
        state.turn == turn && state.limited
    }

    pub(crate) fn allow_closing(&self, turn: u64, round: u32, budget_closing: bool) {
        let mut state = self.state.lock().expect("turn requests poisoned");
        if state.turn == turn {
            state.closing_round = Some(round);
            state.limited |= budget_closing;
        }
    }

    pub(crate) fn admit(&self, turn: u64, round: u32) -> bool {
        let mut state = self.state.lock().expect("turn requests poisoned");
        if state.turn != turn {
            *state = RequestCount {
                turn,
                ..Default::default()
            };
        }
        let closing = state.closing_round == Some(round);
        if self.limit > 0 && state.calls >= u64::from(self.limit) + u64::from(closing) {
            state.limited = true;
            return false;
        }
        state.calls += 1;
        true
    }
}

plexus_service!(LlmSvc => dyn LlmProvider, "llm", Seam, "Model adapter");
plexus_service!(LlmUtilitySvc => dyn LlmProvider, "llm-utility", Seam, "The model for side calls whose result a program consumes — titles, summaries, suggestions — not the conversation");
plexus_service!(ModelsSvc => dyn Models, "models", Seam, "Every model this host can build a provider for, so a row can run a child on a different one");
plexus_service!(ToolsSvc => ToolBox, "tools", Core, "The live tool catalog");
plexus_service!(OutputArtifactsSvc => atomcode_capabilities::tools::ArtifactStore, "output-artifacts", Core, "The existing captured-output store and fetch_output owner");
plexus_service!(SystemPromptSvc => PromptRegistry, "system-prompt", Core, "Ordered prompt fragments");
// Never sent to the model unprompted. It is answered when asked, so a row can
// describe a knob in as much detail as the knob deserves without that detail
// costing tokens on every single request — and, unlike the system prompt, an
// answer may depend on the session asking (see `Descriptions`).
plexus_service!(CommandsSvc => crate::commands::CommandCatalog, "commands", Core, "The commands a person can run from a front end against a session or one agent in it, registered by the rows they belong to");
plexus_service!(OperationsSvc => Descriptions, "operations", Core, "What each row says about itself — how to work it, and its part of this session — answered when asked");
plexus_service!(SessionSvc => SessionLog, "sessions", Core, "The append-only session log of the agent whose realm this is");
plexus_service!(SessionDefaultsSvc => SessionDefaults, "session-defaults", Core, "What the front end's own agent is told about its session: an id, whether to resume it");
plexus_service!(SessionProjectionsSvc => SessionProjections, "session-projections", Core, "Incremental folds over the log");
plexus_service!(SessionPersistenceSvc => dyn SessionPersistence, "session-persistence", Seam, "Durable session storage");
plexus_service!(SkillsSvc => SkillRegistry, "skills", Core, "Markdown skill catalog");
plexus_service!(CodeIndexSvc => CodeIndex, "code-index", Core, "Shared lazily-built code graph");
plexus_service!(FsSvc => dyn FileSystem, "fs", Seam, "One execution world's view of files");
plexus_service!(ShellSvc => dyn Shell, "shell", Seam, "Shell execution for one world: spawn, stream, kill the tree");
plexus_service!(OpenerSvc => dyn Opener, "opener", Seam, "Where a file or URL is shown to the person — the front end's to provide");
plexus_service!(CompactionSvc => dyn Compaction, "compaction", Seam, "History compaction strategy");
plexus_service!(SessionTitleSvc => dyn SessionTitle, "session-title", Seam, "How a session gets named");
plexus_service!(UserQuestionsSvc => dyn UserQuestions, "user-questions", Seam, "Asking a human");
plexus_service!(McpSvc => McpRegistry, "mcp", Core, "Connected MCP servers");
plexus_service!(AgentsSvc => Agents, "agents", Core, "Live agent registry");
plexus_service!(UiSvc => dyn UserInterface, "ui", Seam, "The interaction front end");
plexus_service!(AgentNoticeSinkSvc => dyn AgentNoticeSink, "agent-notice-sink", Seam, "A non-persisted display notice for the running driver");
plexus_service!(WallClockSvc => dyn atomcode_kernel::clock::WallClock, "wall-clock", Seam, "When a session record was committed");
plexus_service!(ControlSvc => dyn Control, "control", Core, "Reconfiguring the running tree");
plexus_service!(FindingsSvc => dyn Findings, "findings", Seam, "Where structured findings are collected");
plexus_service!(SubagentsSvc => dyn Subagents, "subagents", Seam, "Delegating work to a child agent");
plexus_service!(AgentLoopSvc => dyn AgentLoop, "agent-loop", Seam, "The turn driver");
plexus_service!(ApprovalSvc => dyn ApprovalPolicy, "approval", Seam, "Whether a tool call may run");
plexus_service!(AgentHandleSvc => dyn AgentHandleSource, "agent-handle", Seam, "A driver-protocol handle on this harness");
plexus_service!(ModesSvc => Modes, "modes", Core, "Switches a person flips mid-session — plan mode, accept edits — read live by the rows they govern");
/// The body has already passed the ordinary tool gates. A wrapper may decline
/// it or await it once. Only polling the supplied body records ToolStarted.
#[async_trait]
pub trait ToolDispatch: Send + Sync {
    /// Refresh external contributions before this step renders its prompt and tool catalog.
    async fn prepare_step(self: Arc<Self>, _ctx: &Context) {}
    fn applies(&self, _tool: &Arc<dyn Tool>) -> bool {
        true
    }
    async fn prepare(
        &self,
        call: &atomcode_kernel::tool::ToolCall,
        tool: &Arc<dyn Tool>,
    ) -> Result<Option<ToolPreparation>, String>;
    async fn dispatch(
        &self,
        call: &atomcode_kernel::tool::ToolCall,
        context: &atomcode_kernel::tool::ToolContext,
        tool: &Arc<dyn Tool>,
        preparation: &ToolPreparation,
        approval_answered: bool,
        body: futures::future::BoxFuture<'_, atomcode_kernel::tool::ToolResult>,
    ) -> atomcode_kernel::tool::ToolResult;
}
pub struct ToolPreparation {
    pub generation: u64,
    pub token: String,
    pub ask_reason: Option<String>,
}
plexus_service!(ToolDispatchSvc => dyn ToolDispatch, "tool-dispatch", Seam, "Wrap an authorized tool body and process its result");
plexus_service!(ToolDriverSvc => dyn ToolDriver, "tool-driver", Seam, "What a running tool reaches of the person's front end: a progress line, a structured question");
plexus_service!(DelegatedLlmSvc => dyn LlmProvider, "llm-delegated", Seam, "The model a delegated agent runs on when it inherits the conversation's, for a host that keeps a child's spend apart");
plexus_service!(DelegationLaneSvc => DelegationLane, "delegation-lane", Core, "Where a delegated agent may write: the scopes it was given, on its own realm");
plexus_service!(GrantsSvc => dyn atomcode_capabilities::tools::PermissionStore, "grants", Core, "The session's remembered always-allow answers, kept by a host that outlives the tree");
plexus_service!(ProjectRuleStoreSvc => dyn atomcode_capabilities::tools::approval::ProjectRuleStore, "project-rule-store", Core, "Host-owned exact project approval rules");

/// Which names the catalog admits, as the `tools` row was configured.
///
/// The switch a config tree has is the **row**, and a row usually mounts
/// several tools — `tool-fs-world` alone brings five. So "drop `write_file`,
/// keep `read_file`" had no expression, and neither did "let this MCP server
/// offer two of its forty tools": an MCP server's tools are published at
/// runtime by one row, long after any row list was written.
///
/// Hence a policy on the **aggregate** rather than a switch on each
/// contributor: one implementation, and it covers contributors that do not
/// exist yet when the tree is written.
///
/// A pattern is either a tool name (`write_file`, `mcp__github__*`) or a row
/// and a tool (`tool-fs-world:read_file`). The qualified form is what makes
/// **replacing** one tool out of a row possible: exclude the incumbent row's
/// `read_file` and the name is free, so the host's own row registers under it.
/// The bare form excludes that name from everyone, which is what you want for
/// "this tree has no `write_file`, whoever offers one".
///
/// `include` empty means "everything not excluded". A name matching both is
/// excluded — the narrower statement wins, and a host that wrote both meant to
/// carve something out.
#[derive(Default, Clone, Debug)]
pub struct ToolPolicy {
    include: Vec<String>,
    exclude: Vec<String>,
    permission_rules: Arc<atomcode_capabilities::tools::PermissionRules>,
}

impl ToolPolicy {
    pub fn new(include: Vec<String>, exclude: Vec<String>) -> Self {
        Self {
            include,
            exclude,
            ..Self::default()
        }
    }

    /// Apply unconditional permission denies to every contributor, including
    /// tools an MCP server publishes after the catalog is mounted.
    pub fn with_permissions(
        mut self,
        rules: Arc<atomcode_capabilities::tools::PermissionRules>,
    ) -> Self {
        self.permission_rules = rules;
        self
    }

    /// Nothing named, nothing to enforce — the ordinary case, and worth asking
    /// about before a caller pays for a match.
    pub fn is_open(&self) -> bool {
        self.include.is_empty()
            && self.exclude.is_empty()
            && !self.permission_rules.has_tool_denies()
    }

    /// `owner` is the row offering the tool, as the config tree names it.
    pub fn admits(&self, owner: &str, name: &str) -> bool {
        if self.permission_rules.denies_tool(name) {
            return false;
        }
        if self.exclude.iter().any(|p| names(p, owner, name)) {
            return false;
        }
        self.include.is_empty() || self.include.iter().any(|p| names(p, owner, name))
    }
}

/// Does `pattern` name this tool? Qualified patterns match `owner:name`, bare
/// ones match the name alone.
fn names(pattern: &str, owner: &str, name: &str) -> bool {
    match pattern.split_once(':') {
        Some((row, tool)) => glob_matches(row, owner) && glob_matches(tool, name),
        None => glob_matches(pattern, name),
    }
}

/// `*` stands for any run of characters, anywhere in the pattern. Enough for
/// `mcp__github__*` and `*_file`, and small enough to read — a tool name is an
/// identifier, not a path, so there is nothing for a `?` or a class to do.
/// A cheap hash of a sentence, used to pre-filter the duplicate check.
///
/// The full comparison still decides — two different sentences can share a
/// hash — but it only runs for the ones whose hash matched, so the common case
/// (a sentence nobody has said twice) never compares anything in full.
fn hash_of(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn glob_matches(pattern: &str, name: &str) -> bool {
    let mut rest = name;
    let mut parts = pattern.split('*');
    let Some(first) = parts.next() else {
        return pattern == name;
    };
    let Some(stripped) = rest.strip_prefix(first) else {
        return false;
    };
    rest = stripped;
    let mut last: Option<&str> = None;
    for part in parts {
        if let Some(previous) = last.replace(part) {
            // A middle segment: find it anywhere ahead.
            match rest.find(previous) {
                Some(at) => rest = &rest[at + previous.len()..],
                None => return false,
            }
        }
    }
    match last {
        // The pattern had no `*`: it must have consumed the whole name.
        None => rest.is_empty(),
        // The tail after the final `*`.
        Some(tail) => rest.len() >= tail.len() && rest.ends_with(tail),
    }
}

/// One name in the catalog, as a screen needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolListing {
    pub name: String,
    /// The row that offered it, empty when whoever registered it did not say.
    pub owner: String,
    pub state: ToolState,
}

/// Why a tool is or is not on offer to the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    /// The model can call it.
    On,
    /// A person turned it off in this session, and can put it back.
    OffInSession,
    /// The tree was configured without it. Only editing the config changes
    /// this — a command must not, or the config's answer is a suggestion.
    ExcludedByConfig,
}

/// The live tool catalog.
///
/// Deliberately mutable at runtime rather than a snapshot taken at assembly: a
/// tool plugin registers on apply and *unregisters on unload*, so unmounting
/// `tool-bash` removes bash from the model's schema list mid-session with nobody
/// rebuilding anything.
#[derive(Default)]
pub struct ToolBox {
    inherited: Option<(Arc<ToolBox>, BTreeSet<String>)>,
    tools: RwLock<BTreeMap<String, Mounted>>,
    policy: ToolPolicy,
    /// Names actually turned away by [`policy`](Self::policy), so the tree can
    /// say what it dropped rather than the model wondering where a tool went.
    /// Config's answer is final for the life of this tree: a row offered it,
    /// this tree does not have it.
    turned_away: RwLock<BTreeSet<(String, String)>>,
    /// The person's own switches, and the tools they are currently holding
    /// back. Shared with whoever outlives this catalog, so a switch survives
    /// the tree being rebuilt (`ToolSwitches`).
    switches: Arc<ToolSwitches>,
    /// Tools whose guidance is sent with their schema, once searched for, and
    /// the tool that finds them. See [`send_on_demand`](Self::send_on_demand).
    on_demand: RwLock<Option<(String, BTreeSet<String>)>>,
}

/// A tool its row registered: who offered it, and whether a switch is holding
/// it back right now. Held tools stay here rather than being dropped, so
/// turning the switch back on hands over the very tool the row mounted.
struct Mounted {
    inherited: bool,
    owner: String,
    tool: Arc<dyn Tool>,
    held: bool,
}

/// What a person turned off in this session, kept apart from what the config
/// excluded.
///
/// Two lists rather than one, because "off" has to survive tools that do not
/// exist yet — an MCP server publishes its tools whenever it finishes
/// connecting, which may be after the person said to hide them:
///
/// * `off` holds the patterns as they were typed, so a tool arriving later is
///   born hidden;
/// * `on` holds names the person asked back **by name**, which beats a pattern
///   in `off` — "hide this server, except that one tool" is the ordinary shape
///   of the request.
///
/// Neither can widen what the config excluded. A host that removed a tool from
/// the tree removed it; a command must not put it back, or the config's answer
/// is a suggestion.
#[derive(Default, Debug)]
pub struct ToolSwitches {
    off: RwLock<Vec<String>>,
    on: RwLock<BTreeSet<String>>,
}

impl ToolSwitches {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Is this tool currently held back by a switch?
    pub fn holds(&self, owner: &str, name: &str) -> bool {
        if self.on.read().expect("switches poisoned").contains(name) {
            return false;
        }
        self.off
            .read()
            .expect("switches poisoned")
            .iter()
            .any(|p| names(p, owner, name))
    }

    /// Turn `pattern` off. A name asked back earlier loses to this: the person
    /// just said to hide it again.
    pub fn turn_off(&self, pattern: &str) {
        self.on
            .write()
            .expect("switches poisoned")
            .retain(|name| !names(pattern, "", name) && !names(pattern, "*", name));
        let mut off = self.off.write().expect("switches poisoned");
        if !off.iter().any(|p| p == pattern) {
            off.push(pattern.to_string());
        }
    }

    /// Ask `names` back by name, and drop the pattern if it was exactly this.
    pub fn turn_on(&self, pattern: &str, restored: &[String]) {
        self.off
            .write()
            .expect("switches poisoned")
            .retain(|p| p != pattern);
        let mut on = self.on.write().expect("switches poisoned");
        for name in restored {
            on.insert(name.clone());
        }
    }

    /// The patterns currently off, as typed.
    pub fn off(&self) -> Vec<String> {
        self.off.read().expect("switches poisoned").clone()
    }
}

impl ToolBox {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve only the role's permitted names from the live parent catalog.
    /// The child may also mount its own local tools such as tell_parent.
    pub(crate) fn restricted(parent: Arc<ToolBox>, names: Vec<String>) -> Self {
        Self {
            inherited: Some((parent, names.into_iter().collect())),
            ..Self::default()
        }
    }

    fn refresh_inherited(&self) {
        let Some((parent, allowed)) = &self.inherited else {
            return;
        };
        let mut tools = self.tools.write().expect("toolbox poisoned");
        for name in allowed {
            if tools.get(name).is_some_and(|m| !m.inherited) {
                continue;
            }
            if let Some(tool) = parent.get(name) {
                tools.insert(
                    name.clone(),
                    Mounted {
                        inherited: true,
                        owner: String::new(),
                        tool,
                        held: self.switches.holds("", name),
                    },
                );
            } else {
                tools.remove(name);
            }
        }
    }

    /// The catalog the `tools` row builds when a host narrowed it.
    pub fn with_policy(policy: ToolPolicy) -> Self {
        Self {
            policy,
            ..Self::default()
        }
    }

    /// As [`with_policy`](Self::with_policy), over switches the host holds. The
    /// tree is rebuilt for a good many reasons — `/model`, a config reload, a
    /// logout — and a person who turned a tool off did not mean "until the next
    /// one of those".
    pub fn with_policy_and_switches(policy: ToolPolicy, switches: Arc<ToolSwitches>) -> Self {
        Self {
            policy,
            switches,
            ..Self::default()
        }
    }

    /// The switches this catalog answers to, for whoever drives them.
    pub fn switches(&self) -> Arc<ToolSwitches> {
        self.switches.clone()
    }

    /// Add a tool. Pair every call with a `ctx.effect(.. unregister ..)` so the
    /// tool leaves when its plugin does.
    ///
    /// A duplicate name is an error, not last-write-wins: two rows claiming
    /// `read_file` means the config is ambiguous about which execution world the
    /// model is talking to, and silently picking one would be the worst answer.
    /// A name the policy excludes is **not** an error: the row that offered it
    /// mounts as it always did, and the name stays free for whoever the host
    /// meant to have it. That is what makes replacing one tool out of a row
    /// possible at all — the incumbent never takes the name, so a second row
    /// can register under it without colliding.
    pub fn register(&self, tool: Arc<dyn Tool>) -> Result<(), String> {
        self.register_from("", tool)
    }

    /// [`register`](Self::register), saying which row is offering the tool, so
    /// a policy can name one row's copy of a name without excluding the name
    /// itself. The door (`plugins::tools::mount`) passes `ctx.entry()`; there
    /// is nowhere else a row's identity is known.
    pub fn register_from(&self, owner: &str, tool: Arc<dyn Tool>) -> Result<(), String> {
        let name = tool.name().to_string();
        if !self.policy.admits(owner, &name) {
            self.turned_away
                .write()
                .expect("toolbox poisoned")
                .insert((owner.to_string(), name));
            return Ok(());
        }
        let mut tools = self.tools.write().expect("toolbox poisoned");
        if tools.contains_key(&name) {
            return Err(format!(
                "tool `{name}` is already registered; disable the row that owns it before mounting another"
            ));
        }
        // Born held when a switch already names it: an MCP server that finishes
        // connecting after the person hid it does not slip its tools in behind
        // them.
        let held = self.switches.holds(owner, &name);
        tools.insert(
            name,
            Mounted {
                inherited: false,
                owner: owner.to_string(),
                tool,
                held,
            },
        );
        Ok(())
    }

    /// Withdraw a disconnected tool only while its registration is still current.
    pub fn unregister_instance(&self, tool: &Arc<dyn Tool>) {
        let mut tools = self.tools.write().expect("toolbox poisoned");
        if tools
            .get(tool.name())
            .is_some_and(|mounted| Arc::ptr_eq(&mounted.tool, tool))
        {
            tools.remove(tool.name());
        }
    }

    pub fn unregister(&self, name: &str) {
        self.tools.write().expect("toolbox poisoned").remove(name);
    }

    /// Hold back everything `pattern` names, and keep holding it for whatever
    /// registers later. Returns what left the catalog just now.
    ///
    /// A whole MCP server is `mcp__<server>__*`; one of its tools is its full
    /// name. Nothing here reaches the server — the connection stays up, and the
    /// tools come back without reconnecting or authorising again.
    pub fn turn_off(&self, pattern: &str) -> Vec<String> {
        self.refresh_inherited();
        self.switches.turn_off(pattern);
        let mut tools = self.tools.write().expect("toolbox poisoned");
        let mut hidden = Vec::new();
        for (name, mounted) in tools.iter_mut() {
            if !mounted.held && self.switches.holds(&mounted.owner, name) {
                mounted.held = true;
                hidden.push(name.clone());
            }
        }
        hidden
    }

    /// Put back everything `pattern` names that a switch was holding. Returns
    /// what came back. A tool the **config** excluded is not here to come back:
    /// that answer belongs to whoever wrote the tree.
    pub fn turn_on(&self, pattern: &str) -> Vec<String> {
        self.refresh_inherited();
        let mut tools = self.tools.write().expect("toolbox poisoned");
        let wanted: Vec<String> = tools
            .iter()
            .filter(|(name, m)| m.held && names(pattern, &m.owner, name))
            .map(|(name, _)| name.clone())
            .collect();
        self.switches.turn_on(pattern, &wanted);
        for name in &wanted {
            if let Some(mounted) = tools.get_mut(name) {
                mounted.held = false;
            }
        }
        wanted
    }

    /// What the **config** kept out, by the name whoever offered it used.
    /// Unlike [`held_back`](Self::held_back), nothing brings these back: the
    /// tree was written without them.
    pub fn turned_away(&self) -> Vec<String> {
        self.turned_away
            .read()
            .expect("toolbox poisoned")
            .iter()
            .map(|(owner, name)| {
                if owner.is_empty() {
                    name.clone()
                } else {
                    format!("{owner}:{name}")
                }
            })
            .collect()
    }

    /// Every name this catalog knows about and what is true of it, for a screen
    /// that offers the switch: what the model can call, what a person turned
    /// off, and what the config kept out (which no command can undo).
    pub fn listing(&self) -> Vec<ToolListing> {
        self.refresh_inherited();
        let mut out: Vec<ToolListing> = self
            .tools
            .read()
            .expect("toolbox poisoned")
            .iter()
            .map(|(name, m)| ToolListing {
                name: name.clone(),
                owner: m.owner.clone(),
                state: if m.held {
                    ToolState::OffInSession
                } else {
                    ToolState::On
                },
            })
            .collect();
        out.extend(
            self.turned_away
                .read()
                .expect("toolbox poisoned")
                .iter()
                .map(|(owner, name)| ToolListing {
                    name: name.clone(),
                    owner: owner.clone(),
                    state: ToolState::ExcludedByConfig,
                }),
        );
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// What a switch is holding back right now, by name.
    pub fn held_back(&self) -> Vec<String> {
        self.refresh_inherited();
        self.tools
            .read()
            .expect("toolbox poisoned")
            .iter()
            .filter(|(_, m)| m.held)
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn contains_registration(&self, name: &str) -> bool {
        self.refresh_inherited();
        self.tools
            .read()
            .expect("toolbox poisoned")
            .contains_key(name)
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.refresh_inherited();
        self.tools
            .read()
            .expect("toolbox poisoned")
            .get(name)
            .filter(|m| !m.held)
            .map(|m| m.tool.clone())
    }

    /// Say which tools are left out of a request until `door` is asked for them.
    /// They stay mounted and callable; only what the prompt says about them waits
    /// ([`sends`](Self::sends)). Without the door in the catalog nothing waits: a
    /// child given a smaller catalog has no way to ask.
    pub fn send_on_demand(&self, door: &str, tools: impl IntoIterator<Item = String>) {
        *self.on_demand.write().expect("toolbox poisoned") =
            Some((door.to_string(), tools.into_iter().collect()));
    }

    /// Back to sending everything.
    pub fn send_all(&self) {
        *self.on_demand.write().expect("toolbox poisoned") = None;
    }

    /// Whether the prompt may speak of `name`: it is in the catalog, and its
    /// schema does not wait to be asked for.
    pub fn sends(&self, name: &str) -> bool {
        let waits = match &*self.on_demand.read().expect("toolbox poisoned") {
            Some((door, tools)) if tools.contains(name) => Some(door.clone()),
            _ => None,
        };
        self.get(name).is_some() && waits.is_none_or(|door| self.get(&door).is_none())
    }

    /// What the model is shown this round. Read fresh every request, so a
    /// plugin mounted mid-session is visible on the very next one.
    pub fn defs(&self) -> Vec<ToolDef> {
        self.refresh_inherited();
        self.tools
            .read()
            .expect("toolbox poisoned")
            .values()
            .filter(|m| !m.held)
            .map(|m| ToolDef {
                name: m.tool.name().to_string(),
                description: m.tool.description().to_string(),
                parameters: m.tool.parameters_schema(),
            })
            .collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.refresh_inherited();
        self.tools
            .read()
            .expect("toolbox poisoned")
            .iter()
            .filter(|(_, m)| !m.held)
            .map(|(name, _)| name.clone())
            .collect()
    }
}

/// Prompt fragments, contributed by whoever owns the behaviour they describe.
///
/// A tool plugin that needs usage guidance ships it here rather than the persona
/// growing a paragraph about a tool it does not own. Fragments are ordered by an
/// explicit rank so the assembled prompt is stable no matter what order plugins
/// activated in — which also keeps the prefix cacheable.
#[derive(Default)]
pub struct PromptRegistry {
    fragments: RwLock<Vec<Fragment>>,
}

struct Fragment {
    id: String,
    rank: i32,
    text: FragmentText,
}

/// What a fragment says, or how to find out now.
///
/// A fixed fragment is the ordinary case. A live one is for guidance about
/// tools that can leave the catalog while the tree stays up (`/toolbox`): the
/// sentence naming a tool that is no longer offered must go with it, and come
/// back when the tool does.
enum FragmentText {
    Fixed(String),
    Live(LiveFragment),
}

/// Renders a live fragment. The names are on-demand tools to speak of as well,
/// as if their schemas were sent ([`ToolBox::send_on_demand`]).
pub type LiveFragment = Arc<dyn Fn(&[String]) -> Option<String> + Send + Sync>;

impl PromptRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn contribute(&self, id: impl Into<String>, rank: i32, text: impl Into<String>) {
        self.insert(id.into(), rank, FragmentText::Fixed(text.into()));
    }

    /// A fragment whose text is read at render time. Returning `None` withdraws
    /// it for that render without removing its registration.
    pub fn contribute_live(&self, id: impl Into<String>, rank: i32, render: LiveFragment) {
        self.insert(id.into(), rank, FragmentText::Live(render));
    }

    fn insert(&self, id: String, rank: i32, text: FragmentText) {
        let mut fragments = self.fragments.write().expect("prompt registry poisoned");
        fragments.retain(|f| f.id != id);
        fragments.push(Fragment { id, rank, text });
        fragments.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.id.cmp(&b.id)));
    }

    pub fn remove(&self, id: &str) {
        self.fragments
            .write()
            .expect("prompt registry poisoned")
            .retain(|f| f.id != id);
    }

    pub fn render(&self) -> String {
        // Cloned out before evaluating: a live fragment reads the catalog, and
        // must not do it while holding the prompt registry's lock.
        let fragments: Vec<FragmentText> = self
            .fragments
            .read()
            .expect("prompt registry poisoned")
            .iter()
            .map(|f| match &f.text {
                FragmentText::Fixed(text) => FragmentText::Fixed(text.clone()),
                FragmentText::Live(render) => FragmentText::Live(render.clone()),
            })
            .collect();
        fragments
            .into_iter()
            .filter_map(|text| match text {
                FragmentText::Fixed(text) => Some(text),
                FragmentText::Live(render) => render(&[]),
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// What the prompt would say beyond what it says now if the schemas of
    /// `tools` were sent: the lines to hand over together with those schemas. The
    /// prompt itself stays as it is, and with it the provider's cached prefix.
    pub fn guidance_for(&self, tools: &[String]) -> String {
        let live: Vec<LiveFragment> = self
            .fragments
            .read()
            .expect("prompt registry poisoned")
            .iter()
            .filter_map(|f| match &f.text {
                FragmentText::Live(render) => Some(render.clone()),
                FragmentText::Fixed(_) => None,
            })
            .collect();
        live.into_iter()
            .filter_map(|render| {
                let with = render(tools)?;
                let now = render(&[]).unwrap_or_default();
                let said: BTreeSet<&str> = now.lines().collect();
                let new: Vec<&str> = with.lines().filter(|line| !said.contains(line)).collect();
                (!new.is_empty()).then(|| new.join("\n"))
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Read one currently mounted contribution without parsing the assembled
    /// prompt or reloading its source. Removal/replacement has the same owner
    /// and visibility as `render()`.
    pub fn fragment(&self, id: &str) -> Option<String> {
        let text = self
            .fragments
            .read()
            .expect("prompt registry poisoned")
            .iter()
            .find(|fragment| fragment.id == id)
            .map(|fragment| match &fragment.text {
                FragmentText::Fixed(text) => Ok(text.clone()),
                FragmentText::Live(render) => Err(render.clone()),
            });
        match text {
            Some(Ok(text)) => Some(text),
            Some(Err(render)) => render(&[]),
            None => None,
        }
    }

    pub fn ids(&self) -> Vec<String> {
        self.fragments
            .read()
            .expect("prompt registry poisoned")
            .iter()
            .map(|f| f.id.clone())
            .collect()
    }
}

/// Which question a description answers — the `aspect` a `describe_self` caller
/// names. The tool owns this vocabulary; the rows own every answer in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aspect {
    /// This session: where it is kept, what it is called, how it is continued.
    Session,
    /// How to work the running system: the knobs, and who turns them.
    Operations,
    /// The settings file that configured this tree, and what in it is safe to
    /// edit. Said by whatever read that file.
    Settings,
    /// The models work may be delegated to. Said by the row that tells the agent
    /// a catalog exists; how a delegation names one is each tool's own
    /// description.
    Models,
}

/// A description computed when it is asked for, from the asking agent's
/// context. `None` when the row has nothing to say about this particular asker.
pub type LiveDescription = Arc<dyn Fn(&Context) -> Option<String> + Send + Sync>;

enum Said {
    Fixed(String),
    Live(LiveDescription),
}

struct Description {
    id: String,
    aspect: Aspect,
    rank: i32,
    said: Said,
}

/// What each row says about itself, answered on request.
///
/// One registry for every domain, not one per domain. A row that keeps
/// sessions, picks the model or holds memory describes its part here — as
/// fixed text when the answer is settled at mount, or as a closure when it
/// depends on who asks and when (this session's file, the model after a
/// `/model`). `describe_self` renders; it knows no domain, so it cannot answer
/// for a row that is not mounted or miss one that is.
///
/// Not a [`PromptRegistry`], on purpose: a description may be computed per
/// session, and the system prompt must never be. Keeping the two types apart
/// is what makes a per-session value in the prompt impossible rather than
/// merely discouraged.
#[derive(Default)]
pub struct Descriptions {
    entries: RwLock<Vec<Description>>,
}

impl Descriptions {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, id: String, aspect: Aspect, rank: i32, said: Said) {
        let mut entries = self.entries.write().expect("descriptions poisoned");
        entries.retain(|e| e.id != id);
        entries.push(Description {
            id,
            aspect,
            rank,
            said,
        });
        entries.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.id.cmp(&b.id)));
    }

    pub fn contribute(
        &self,
        aspect: Aspect,
        id: impl Into<String>,
        rank: i32,
        text: impl Into<String>,
    ) {
        self.insert(id.into(), aspect, rank, Said::Fixed(text.into()));
    }

    pub fn contribute_live(
        &self,
        aspect: Aspect,
        id: impl Into<String>,
        rank: i32,
        describe: LiveDescription,
    ) {
        self.insert(id.into(), aspect, rank, Said::Live(describe));
    }

    pub fn remove(&self, id: &str) {
        self.entries
            .write()
            .expect("descriptions poisoned")
            .retain(|e| e.id != id);
    }

    /// Everything said under `aspect`, for the agent whose context is `asking`.
    ///
    /// **One sentence, once.** Two rows that say the same thing — the twins
    /// that share a table, say — would otherwise put the same paragraph in
    /// front of the model twice. The model reads the first one and the second
    /// is noise; and a person reading `describe_self` sees the build
    /// repeating itself.
    ///
    /// The first occurrence wins, and the entries are in rank order, so the
    /// sentence that is kept is the one the ranking prefers.
    pub fn render(&self, aspect: Aspect, asking: &Context) -> Vec<String> {
        // Taken out of the lock first: a live description reads live state, and
        // must not do it while holding what a row unloading right now needs.
        let said: Vec<Result<String, LiveDescription>> = self
            .entries
            .read()
            .expect("descriptions poisoned")
            .iter()
            .filter(|e| e.aspect == aspect)
            .map(|e| match &e.said {
                Said::Fixed(text) => Ok(text.clone()),
                Said::Live(describe) => Err(describe.clone()),
            })
            .collect();
        // Dedupe by hash, and compare in full only for the ones whose hash
        // matched: a duplicate almost surely hashes the same, and a sentence
        // that survives is kept as it is — nothing is cloned to remember it.
        let mut kept: Vec<String> = Vec::new();
        let mut hashes: HashSet<u64> = HashSet::new();
        for text in said.into_iter().filter_map(|s| match s {
            Ok(text) => Some(text),
            Err(describe) => describe(asking),
        }) {
            let hash = hash_of(&text);
            if hashes.contains(&hash) && kept.iter().any(|said| said == &text) {
                continue;
            }
            hashes.insert(hash);
            kept.push(text);
        }
        kept
    }

    pub fn ids(&self) -> Vec<String> {
        self.entries
            .read()
            .expect("descriptions poisoned")
            .iter()
            .map(|e| e.id.clone())
            .collect()
    }
}

/// Durable session storage. A seam: the shipped provider appends JSONL under
/// the harness home, but the same interface covers a database, an object store,
/// or nothing at all.
///
/// It receives *events*, not messages — persistence that stored the projection
/// instead of the facts could not reproduce a UI replay or a different
/// compaction after the fact.
#[async_trait]
pub trait SessionPersistence: Send + Sync {
    /// Record a session's header, once, before any of its events. A session
    /// the store already holds keeps the header it has: this is where a new
    /// file gets its first line, not where an old one is rewritten.
    async fn begin(&self, _header: &crate::session::SessionHeader) -> Result<(), String> {
        Ok(())
    }

    /// The header a stored session was created with — `None` for a store that
    /// keeps none, or a file written before there was one.
    async fn header(
        &self,
        _session_id: &str,
    ) -> Result<Option<crate::session::SessionHeader>, String> {
        Ok(None)
    }

    /// What `session/list` wants to say about one session without replaying
    /// it into an agent: the header, the name, and how much happened.
    async fn describe(&self, session_id: &str) -> Result<Option<SessionSummary>, String> {
        let header = self.header(session_id).await?;
        let events = self.load(session_id).await?;
        if header.is_none() && events.is_empty() {
            return Ok(None);
        }
        let inherited = header.as_ref().map(|h| h.inherited).unwrap_or(0);
        let title = events
            .iter()
            .skip(inherited)
            .rev()
            .find_map(|e| match &e.event {
                crate::session::SessionEvent::Titled { title, .. } => Some(title.clone()),
                _ => None,
            });
        let turns = events
            .iter()
            .filter(|e| matches!(e.event, crate::session::SessionEvent::TurnStart { .. }))
            .count();
        Ok(Some(SessionSummary {
            header,
            title,
            turns,
            events: events.len(),
        }))
    }

    /// Append everything after `cursor`. Implementations must be idempotent for
    /// a re-sent range: a crash between write and cursor update is normal.
    async fn append(&self, session_id: &str, events: &[LoggedEvent]) -> Result<(), String>;

    /// Replay a session's events in order.
    async fn load(&self, session_id: &str) -> Result<Vec<LoggedEvent>, String>;

    /// Delete an inactive session and its owned files. Returns false when no
    /// session exists. Backends must opt in to this destructive operation.
    async fn delete(&self, _session_id: &str) -> Result<bool, String> {
        Err(
            atomcode_config::i18n::t(atomcode_config::i18n::Msg::SessionStoreDeleteUnsupported)
                .into_owned(),
        )
    }

    /// The sessions a person can pick up, newest first where the backend can
    /// tell. A delegated agent's session — a team member, a task child — is
    /// not one of them: it is kept under its parent, not beside it
    /// (`docs/adr/0024` §11), and [`Self::children`] is how it is found.
    async fn list(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    /// Where a title that comes back after this tree has ended is kept.
    /// `None`: it is dropped, and the session's next prompt asks again.
    fn late_titles(&self) -> Option<Arc<dyn LateTitles>> {
        None
    }

    /// The headers of the sessions whose header names `parent` — what a resumed
    /// lead reads to bring its team back.
    async fn children(&self, _parent: &str) -> Result<Vec<crate::session::SessionHeader>, String> {
        Ok(Vec::new())
    }

    /// Whether somebody has this session open to write to it: another program, or the
    /// agents this one is about to replace.
    async fn in_use(&self, _session_id: &str) -> bool {
        false
    }

    /// Where this session's events actually land, in whatever terms the backend
    /// uses — a path, a URL, a table name.
    ///
    /// The store answers because the store is the only thing that knows. A
    /// caller that recomputed the path from the same config would be a second
    /// copy of the rule, and the copy is what drifts.
    fn location(&self, _session_id: &str) -> Option<String> {
        None
    }
}

/// The `session` row's answer for the agent a front end creates on its own:
/// which id it gets and whether that id's stored log is replayed first. Read
/// by [`crate::agent::CreateAgent::root`]; an agent created any other way — a
/// delegated child, an ACP session — names its own.
#[derive(Clone, Debug, Default)]
pub struct SessionDefaults {
    pub id: Option<String>,
    pub resume: bool,
    /// The conversation to start from, when the host keeps sessions somewhere
    /// the `session-persistence` seam does not read.
    ///
    /// A host whose durable store is not this tree's (the coding runtime keeps
    /// native snapshots) cannot say "resume" — that would replay whatever the
    /// seam holds — so it hands the events over instead. A non-empty seed wins
    /// over `resume`, the same precedence [`crate::agent::CreateAgent`] already
    /// gives an explicit seed.
    pub seed: Vec<crate::session::LoggedEvent>,
}

/// Switches a person flips while a session runs.
///
/// Live rather than row config because flipping one must not remount anything:
/// a remount is a new row instance, and a gate that holds a session grant would
/// lose it on every toggle. The host that owns the switches provides this; a
/// row it governs reads the flag at the moment it decides, and a tree with no
/// host reads its own row config instead.
#[derive(Clone, Debug, Default)]
pub struct Modes {
    /// Read-only exploration.
    pub plan: Arc<std::sync::atomic::AtomicBool>,
    /// Edits inside the workspace are applied without asking.
    pub accept_edits: Arc<std::sync::atomic::AtomicBool>,
    /// Auto: nobody is asked before a tool runs. The approval is still written
    /// down, as answered by [`ANSWERED_BY_MODE`] — see the handle's approval.
    pub auto: Arc<std::sync::atomic::AtomicBool>,
}

/// One stored session, as a list would show it.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionSummary {
    /// `None` for a file written before headers existed.
    pub header: Option<crate::session::SessionHeader>,
    pub title: Option<String>,
    pub turns: usize,
    pub events: usize,
}

/// Where to cut the history, what to leave in its place, and what the model sees
/// shortened from here on.
#[derive(Clone, Debug, Default)]
pub struct CompactionDecision {
    /// Everything at or below this sequence number stops being model-visible.
    /// `0` folds nothing.
    pub through: crate::session::SeqNo,
    /// What the model sees instead.
    pub summary: String,
    /// Events at or below this are not folded — the session's first request.
    /// `0` folds from the start.
    pub from: crate::session::SeqNo,
    /// Messages the model sees in other words from here on: stubbed tool
    /// output, a message too large to send.
    pub rewrites: Vec<crate::session::RewrittenText>,
    /// For the person, when the compaction did less than was asked.
    pub note: Option<String>,
}

impl CompactionDecision {
    /// Fold everything at or below `through` into `summary`.
    pub fn fold(through: crate::session::SeqNo, summary: impl Into<String>) -> Self {
        Self {
            through,
            summary: summary.into(),
            ..Self::default()
        }
    }

    /// Whether committing it would change anything.
    pub fn is_empty(&self) -> bool {
        self.through == 0 && self.rewrites.is_empty()
    }
}

/// Why compaction is being asked for, and the pressure it answers to.
#[derive(Clone, Debug)]
pub struct CompactionAsk {
    /// Exclusive budget for session messages after reserving the request's
    /// system prefix, output and estimation margin. None outside preflight/retry:
    /// on an `Auto` ask it means the request about to go out does not fit.
    pub history_limit: Option<u32>,
    /// Pressure before a request, the provider refusing one as too long, or a
    /// person asking (with the topic they gave).
    pub trigger: atomcode_kernel::message::CompactTrigger,
    /// The model's context window. `0` when unknown.
    pub window: u32,
    /// Prompt tokens the provider reported for the last request. `0` when none.
    pub used_tokens: u32,
}

/// One attempt, including why it could not produce a safe reduction.
#[derive(Clone, Debug, Default)]
pub struct CompactionAttempt {
    pub decision: Option<CompactionDecision>,
    pub diagnostic: Option<atomcode_kernel::message::CompactionDiagnostic>,
}

/// History compaction. A seam because the right answer differs by deployment:
/// a model-free summary is cheap and always available, a model-written one is
/// better and costs a call, and a token-budget-aware pruner is different again.
#[async_trait]
pub trait Compaction: Send + Sync {
    fn describe(&self) -> String;
    /// `None` means no safe reduction was produced. Use `compact_attempt` to
    /// distinguish genuinely empty work from a failed summary or refused plan.
    async fn compact(
        &self,
        log: &crate::session::SessionLog,
        ask: &CompactionAsk,
    ) -> Option<CompactionDecision>;
    /// Detailed result; old strategies keep their existing behavior by default.
    async fn compact_attempt(
        &self,
        log: &crate::session::SessionLog,
        ask: &CompactionAsk,
    ) -> CompactionAttempt {
        CompactionAttempt {
            decision: self.compact(log, ask).await,
            diagnostic: None,
        }
    }
    /// Whether [`compact`](Self::compact) would call a model for this ask: a
    /// compaction slow enough that a person should see it start.
    fn calls_model(&self, log: &crate::session::SessionLog, ask: &CompactionAsk) -> bool {
        let _ = (log, ask);
        false
    }
}

/// Reconfiguring the tree while it runs.
///
/// `App::patch` can already replace any row without disturbing the rest — the
/// missing piece was a way to reach it from inside. A front end holds a
/// `Context`, not the `App`, so the host puts this in the tree and every front
/// end gets the same capability without knowing how the host is structured.
///
/// **Not reentrant.** A patch unloads and remounts fibers, so calling it from
/// inside a plugin's `apply` would deadlock; the implementation refuses rather
/// than hanging.
#[async_trait]
pub trait Control: Send + Sync {
    /// Apply a patch layer, given as TOML. Returns a description of what moved.
    async fn patch(&self, toml: &str) -> Result<String, String>;

    /// The running tree, as `--dump-config` prints it.
    async fn dump(&self) -> String;

    /// Check the running composition. Empty means consistent.
    async fn audit(&self) -> Vec<String>;

    /// Row ids currently in the tree, with whether each is enabled.
    async fn rows(&self) -> Vec<(String, String, bool)>;

    /// One row's config, as the JSON the tree holds. `None` when there is no
    /// such row.
    async fn row_config(&self, id: &str) -> Option<serde_json::Value>;
}

/// Handing out a driver-protocol handle.
///
/// A seam rather than a return value, because whoever embeds this harness holds
/// a [`Context`], not the plugin — the same way every other front end resolves
/// what it needs from the tree. Its consumer is outside the tree by
/// construction; that is what makes it a handle.
pub trait AgentHandleSource: Send + Sync {
    /// The handle, once. A second caller gets `None`: two owners of one command
    /// channel is two drivers fighting over one conversation.
    fn take(&self) -> Option<atomcode_kernel::agent::AgentHandle>;
}

/// The front end: whoever drives agents and talks to a person.
///
/// A seam, so "run one prompt and exit", "a terminal session", "a web server"
/// and "an ACP endpoint" are four rows rather than four binaries. The runtime
/// hands it the context and gets out of the way; everything a front end needs —
/// the agent registry, the session log, the event stream — it resolves for
/// itself.
#[async_trait]
pub trait UserInterface: Send + Sync {
    fn describe(&self) -> String;

    /// Drive the interaction to completion.
    ///
    /// `initial` is whatever the launcher was given on the command line, which
    /// a one-shot front end treats as the whole job and an interactive one
    /// treats as the first message.
    async fn run(&self, ctx: &Context, initial: Option<String>) -> Result<(), String>;

    /// Run a slash command the way a person typing it would.
    ///
    /// Default: nothing — a front end without a command surface has nothing to
    /// run. A screen that has one runs it through its own dispatch and shows
    /// what it said, which is how a row off the loop (onboarding's wizard, at
    /// the end of a login) asks the screen to open the session that work made
    /// possible.
    fn run_slash(&self, _line: &str) {}

    /// Put a line of the front end's own into what the person is reading.
    ///
    /// Default: nothing — a front end with no scrollback has nowhere to put it.
    /// The one that has one appends it to the conversation, which is how a row
    /// says something *while it works* rather than only when it returns: a
    /// login shows a QR code, a URL and each step it is on, and a modal would
    /// make that a frame the person has to read before it goes away.
    fn say(&self, _text: &str) {}

    /// Put a scannable code into the front end's scrollback.
    ///
    /// This is presentation rather than pre-rendered text: a terminal front end
    /// must choose glyphs and colours from its measured capabilities. Default:
    /// nothing. Callers must also say the underlying URL, so a front end that
    /// cannot draw the code still leaves the operation possible.
    fn show_qr(&self, _data: &str) {}
}

/// Keeps a title whose session's tree ended while the namer was answering — a
/// web chat closes its tree as soon as the turn ends. Obtained while the tree
/// stands and used after, so an implementation holds neither the session's log
/// nor its lease: the session may be deleted or opened again meanwhile.
pub trait LateTitles: Send + Sync {
    /// `asked_at` is the prompt the title was made from. A title is not kept
    /// for a prompt that was taken back since, for a session that has a name by
    /// now, or for one that is gone.
    fn keep(&self, session: &str, title: &str, asked_at: atomcode_kernel::session::SeqNo);
}

/// Naming a session. A seam because the cheap answer (the first prompt) and the
/// good answer (a model call) are different trade-offs, not different quality
/// levels of one implementation.
#[async_trait]
pub trait SessionTitle: Send + Sync {
    fn describe(&self) -> String;
    async fn title(&self, log: &SessionLog) -> Option<String>;
    /// Name a session that has ALREADY been named once — `/retitle` asks for
    /// this. The automatic [`SessionTitle::title`] fires once, off the first
    /// prompt, while the session still looked like that prompt; a conversation
    /// drifts, so a re-ask should read where it ended up. Implementations that
    /// only know how to name a first prompt keep the [`SessionTitle::title`]
    /// behaviour by default; the ones that can read the whole log override
    /// this. The newest prompt alone is not what a session is about: it is as
    /// often "go on" or "commit it".
    async fn retitle(&self, log: &SessionLog) -> Option<String> {
        self.title(log).await
    }
}

/// Questions put to a person, and their answers — session vocabulary, so the
/// kernel's (`docs/adr/0024` §6). Re-exported where the seams have always named them.
pub use atomcode_kernel::session::{
    AboutCall, Answer, Question, ANSWERED_BY_MODE, ANSWER_ALLOW, ANSWER_ALWAYS, ANSWER_ALWAYS_ALL,
    ANSWER_DENY, ANSWER_REASON_EXPIRED, ANSWER_REASON_UNDELIVERED,
};

/// What came of asking a person.
///
/// `Option<String>` could not tell three different facts apart: a person said
/// no, nobody answered in time, and the question never reached anyone. Every
/// front end that timed out therefore reported a refusal the person never
/// made, and the model read "the user declined" for a decision that was never
/// delivered. This is the same answer with the why kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerOutcome {
    /// The person answered, with one of the words the question offered.
    Answered(String),
    /// The person closed the question without choosing — a refusal they made.
    Declined,
    /// Nobody answered before the asker's deadline. Not a refusal.
    Expired,
    /// The question could not be put to anyone (no front end, socket gone).
    Undelivered(String),
}

impl AnswerOutcome {
    /// The answer itself, for callers that only act on consent.
    pub fn answer(&self) -> Option<&str> {
        match self {
            Self::Answered(value) => Some(value.as_str()),
            _ => None,
        }
    }

    /// Collapse to the seam's old contract — `None` for every way of not being
    /// answered — for callers that have nothing better to say than "no".
    pub fn into_answer(self) -> Option<String> {
        match self {
            Self::Answered(value) => Some(value),
            _ => None,
        }
    }

    /// The [`atomcode_kernel::session::SessionEvent::Answered`] `reason` this
    /// outcome carries into the log, if any.
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Answered(_) | Self::Declined => None,
            Self::Expired => Some(ANSWER_REASON_EXPIRED),
            Self::Undelivered(_) => Some(ANSWER_REASON_UNDELIVERED),
        }
    }
}

/// Asking a human. `None` means "no answer" — every caller must treat that as a
/// refusal, never as consent.
#[async_trait]
pub trait UserQuestions: Send + Sync {
    fn describe(&self) -> String;
    /// Put the question and wait. The returned string is an [`Answer::value`].
    async fn ask(&self, question: &Question) -> Option<String>;

    /// The same exchange, saying why there was no answer.
    ///
    /// The default keeps every front end that only ever answers or refuses
    /// unchanged: it reads its own [`UserQuestions::ask`], where `None` is a
    /// refusal the front end made. A front end that knows more — one that can
    /// time out, or fail to reach anybody — overrides this so a refusal it never
    /// received is not reported as one the person made.
    async fn ask_outcome(&self, question: &Question) -> AnswerOutcome {
        match self.ask(question).await {
            Some(answer) => AnswerOutcome::Answered(answer),
            None => AnswerOutcome::Declined,
        }
    }

    /// Ordinary questions may finish their foreground wait while remaining
    /// answerable. Approval callers continue to use their own decision path.
    async fn ask_reply(&self, question: &Question, _call_id: Option<&str>) -> QuestionReply {
        match self.ask_outcome(question).await {
            AnswerOutcome::Answered(answer) => QuestionReply::Answered(answer),
            AnswerOutcome::Declined => QuestionReply::Unanswered,
            AnswerOutcome::Expired => QuestionReply::Expired,
            AnswerOutcome::Undelivered(why) => QuestionReply::Undelivered(why),
        }
    }
}

pub enum QuestionReply {
    Answered(String),
    Unanswered,
    Expired,
    Undelivered(String),
    Failed(String),
    Pending(atomcode_capabilities::tools::request_user_input::PendingUserQuestion),
}

/// Tells the person something once, without recording it in the session log.
///
/// Most notices are committed ([`crate::session::NoticeKind`]) so a driver that
/// was not attached can still replay them. One that only matters at the moment
/// it happens — "this resumed session came back heavy" — is not worth a new
/// `NoticeKind`: older releases refuse a log with a kind they do not know.
///
/// Filled by the handle rows (`ui-handle`, `ui-handle-questions`). Where nobody
/// fills it, or no driver is connected, the hint is dropped; it is never
/// committed instead.
pub trait AgentNoticeSink: Send + Sync {
    fn describe(&self) -> String;
    /// Show `detail`, which is about `session`, as an
    /// [`atomcode_kernel::event::AgentEvent::Hint`]. Dropped when `session` is
    /// not the conversation the driver is on.
    fn hint(&self, session: &str, detail: String);
}

/// What a delegated task produced.
#[derive(Clone, Debug)]
pub struct SubagentOutcome {
    pub text: String,
    pub rounds: u32,
    pub tool_calls: u32,
    pub stop: StopReason,
    pub error: Option<String>,
    /// Events the child's own log accumulated. Reported, not returned: the
    /// point of delegation is that the parent does not carry the transcript.
    pub transcript_len: usize,
}

impl SubagentOutcome {
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            text: String::new(),
            rounds: 0,
            tool_calls: 0,
            stop: StopReason::ProviderError,
            error: Some(message.into()),
            transcript_len: 0,
        }
    }

    /// What the parent model sees. The child's transcript stays in the child.
    pub fn report(&self) -> String {
        if let Some(error) = &self.error {
            return format!("Subagent failed: {error}");
        }
        format!(
            "{}\n\n[subagent: {} round(s), {} tool call(s), {:?}]",
            self.text, self.rounds, self.tool_calls, self.stop
        )
    }
}

/// Where a review or audit puts what it found.
///
/// A seam because the destination differs by deployment: a CLI prints, CI posts
/// to a pull request, a web front end renders, an eval counts.
pub trait Findings: Send + Sync {
    fn describe(&self) -> String;
    /// Everything reported so far.
    fn all(&self) -> Vec<atomcode_capabilities::tools::Finding>;
    /// Everything reported, clearing the sink.
    fn take(&self) -> Vec<atomcode_capabilities::tools::Finding>;
}

/// One delegated job, as asked for.
///
/// A struct rather than a growing argument list: what a delegation may state
/// grows with what a deployment turns out to need — a model, then an effort —
/// and each addition as a positional argument is a silent change of meaning at
/// every call site.
#[derive(Debug, Clone, Copy, Default)]
pub struct Delegation<'a> {
    /// What the child should accomplish.
    pub task: &'a str,
    /// How the child is listed to a person ([`atomcode_kernel::agent::AgentDescription::label`]).
    pub label: &'a str,
    /// Standing instructions for the child.
    pub instructions: &'a str,
    /// A selection id from the [`Models`] seam, or `None` to run the child on
    /// the conversation's own model. An id the catalog does not offer is an
    /// error, never a silent fallback: a subagent quietly running on a different
    /// model than was asked for is the one outcome nobody could spot.
    pub model: Option<&'a str>,
    /// How hard the child should think, for a model that accepts the knob.
    /// `None` leaves whatever the tree already decided (the `reasoning-effort`
    /// row) in charge — the right default, and the wrong thing to be stuck with
    /// when the delegated job is a five-minute survey and the conversation is
    /// set to `max`.
    pub effort: Option<&'a str>,
}

/// Delegation. A seam because "a child agent in this process", "a fork of this
/// session" and "another product entirely" are all legitimate answers behind
/// one interface.
#[async_trait]
pub trait Subagents: Send + Sync {
    fn describe(&self) -> String;
    async fn spawn(&self, work: Delegation<'_>) -> SubagentOutcome;
}

/// The turn driver. A seam like any other: the shipped loop is one row in the
/// config tree, and a different loop (a plan-first driver, a replay harness, a
/// remote delegator) is a different row filling the same slot.
///
/// It drives an [`Agent`] rather than taking a prompt, because a turn is not a
/// function call: input arrives through the agent's inbox, and a message that
/// lands mid-turn belongs to the turn already running.
#[async_trait]
pub trait AgentLoop: Send + Sync {
    /// Run one turn for `agent`: open, claim, step until nothing is owed, close.
    /// Returns immediately with an empty turn when the inbox has nothing waking.
    async fn drive(&self, agent: &Agent) -> TurnOutcome;
}

/// Whether a tool call may run, asked before execution.
/// A grant scope meaning "this decision may never be remembered".
///
/// It needs a value of its own because EMPTY is already taken: several tools
/// return an empty scope to mean a TOOL-WIDE grant — "always allow every edit
/// this session" (`tools/edit.rs`, `tools/parallel_edit.rs`). Reusing empty for
/// "never" silently turned those into un-grantable, which is how this constant
/// came to exist. A NUL byte is not a path, an argument or a command, so nothing
/// real collides with it.
pub const NEVER_GRANT: &str = "\u{0}never-grant";

#[async_trait]
pub trait ApprovalPolicy: Send + Sync {
    async fn decide(
        &self,
        call: &atomcode_kernel::tool::ToolCall,
        tool: &Arc<dyn Tool>,
    ) -> Decision;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(String),
}

#[derive(Clone, Debug, Default)]
pub struct TurnOutcome {
    /// Identity for listeners above more than one agent realm.
    pub session_id: String,
    /// Final provider failure, live metadata rather than another stored fact.
    pub provider_error: Option<crate::events::RequestError>,
    pub text: String,
    /// Which turn this was, 1-based within the session.
    pub turn: u64,
    /// Steps taken. A step is one model request plus the tools it called.
    pub steps: u32,
    /// Kept as an alias for `steps` while callers migrate.
    pub rounds: u32,
    pub tool_calls: u32,
    pub stop: StopReason,
    pub error: Option<String>,
}

/// Why a turn ended — the kernel's one enum, re-exported where the loop has
/// always named it. There used to be a second copy here that the handle pump
/// translated (`docs/adr/0021` §6).
pub use atomcode_kernel::event::StopReason;

/// What a running tool can reach of the front end driving its agent.
///
/// A kernel agent hands every tool a progress sink tagged with the call's id and
/// a requester for structured questions. A tool written against that context —
/// `task` narrating its subtasks, `request_user_input` asking a choice — works
/// the same on this loop only if something here hands it the same two things.
/// The front end is that something: it owns the channel both travel on.
///
/// Keyed by session, because the answer depends on whose tool it is. A delegated
/// child's call has no line to the person; only the agent the front end drives
/// does.
pub trait ToolDriver: Send + Sync {
    /// Where this call's progress goes. `noop` when nobody is listening.
    fn progress(&self, session: &str, call_id: &str) -> atomcode_kernel::tool::ProgressSink;
    /// A round trip to the person, or `None` when this session has nobody to ask.
    fn requester(&self, session: &str) -> Option<atomcode_kernel::request::Requester>;
}

/// The files a delegated agent was given to write, as scopes (globs relative to
/// its working directory). Provided on the agent's own realm by whoever
/// delegated it; an agent without one may write anywhere in its workspace, and
/// `delegation-bounds` holds it to that.
#[derive(Clone, Debug)]
pub struct DelegationLane {
    pub scopes: Vec<String>,
}

#[cfg(test)]
mod tool_policy_tests {
    use super::ToolPolicy;

    #[test]
    fn allow_and_argument_deny_rules_leave_the_tool_catalog_open() {
        let rules = atomcode_capabilities::tools::PermissionRules::parse(
            &["Bash(python3 *)".into()],
            &["Bash(rm *)".into()],
        )
        .0;
        let policy = ToolPolicy::default().with_permissions(std::sync::Arc::new(rules));
        assert!(policy.is_open());
        assert!(policy.admits("tool-bash", "bash"));
    }

    #[test]
    fn static_permissions_cannot_be_reopened_by_an_include_or_session_switch() {
        use super::{ToolBox, ToolState, ToolSwitches};
        use atomcode_capabilities::tools::{PermissionRules, WebFetchTool};
        use std::sync::Arc;
        let rules = PermissionRules::parse(
            &["WebFetch".into()],
            &["WebFetch".into(), "Bash(rm *)".into()],
        )
        .0;
        let policy = ToolPolicy::new(vec!["web_fetch".into(), "bash".into()], vec![])
            .with_permissions(Arc::new(rules));
        assert!(!policy.admits("late-mcp", "WebFetch"));
        assert!(policy.admits("tool-bash", "bash"));
        let tools = ToolBox::with_policy_and_switches(policy, ToolSwitches::new());
        tools
            .register_from("late-web", Arc::new(WebFetchTool))
            .unwrap();
        assert!(tools.get("web_fetch").is_none());
        assert!(tools.turn_on("web_fetch").is_empty());
        assert_eq!(tools.listing()[0].state, ToolState::ExcludedByConfig);
    }

    fn policy(exclude: &[&str]) -> ToolPolicy {
        ToolPolicy::new(vec![], exclude.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn a_pattern_without_a_star_is_the_whole_name() {
        let p = policy(&["read_file"]);
        assert!(!p.admits("tool-fs", "read_file"));
        assert!(p.admits("tool-fs", "read_file_2"));
        assert!(p.admits("tool-fs", "my_read_file"));
    }

    #[test]
    fn a_star_stands_for_any_run_including_none() {
        let p = policy(&["mcp__github__*"]);
        assert!(!p.admits("mcp-host", "mcp__github__create_issue"));
        assert!(!p.admits("mcp-host", "mcp__github__"));
        assert!(p.admits("mcp-host", "mcp__gitlab__create_issue"));

        let tail = policy(&["*_file"]);
        assert!(!tail.admits("tool-fs", "read_file"));
        assert!(tail.admits("tool-fs", "read_file_range"));

        let middle = policy(&["mcp__*__delete_*"]);
        assert!(!middle.admits("mcp-host", "mcp__github__delete_repo"));
        assert!(middle.admits("mcp-host", "mcp__github__create_repo"));

        assert!(!policy(&["*"]).admits("anything", "at_all"));
    }

    #[test]
    fn a_qualified_pattern_names_one_rows_copy() {
        let p = policy(&["tool-fs-world:read_file"]);
        assert!(!p.admits("tool-fs-world", "read_file"));
        assert!(
            p.admits("my-read-file", "read_file"),
            "which is what leaves the name free for a replacement"
        );
    }

    #[test]
    fn an_empty_include_admits_everything_the_exclude_leaves() {
        let open = ToolPolicy::new(vec![], vec![]);
        assert!(open.is_open());
        assert!(open.admits("any-row", "any_tool"));

        let only = ToolPolicy::new(vec!["read_file".into(), "grep".into()], vec!["grep".into()]);
        assert!(only.admits("tool-fs", "read_file"));
        assert!(!only.admits("tool-search", "glob"), "not on the list");
        assert!(!only.admits("tool-search", "grep"), "exclude beats include");
    }
}

#[cfg(test)]
mod prompt_fragment_tests {
    #[test]
    fn reading_a_fragment_tracks_its_owner_replacing_and_withdrawing_it() {
        let prompts = super::PromptRegistry::new();
        prompts.contribute("persona", 0, "unrelated persona");
        prompts.contribute("project-instructions", 1, "original rules");
        let original = prompts.fragment("project-instructions").unwrap();
        assert_eq!(original, "original rules");
        prompts.contribute("project-instructions", 1, "replacement rules");
        assert_eq!(
            prompts.fragment("project-instructions").as_deref(),
            Some("replacement rules")
        );
        assert_eq!(
            original, "original rules",
            "a captured evaluation input remains immutable"
        );
        prompts.remove("project-instructions");
        assert!(prompts.fragment("project-instructions").is_none());
        assert_eq!(prompts.render(), "unrelated persona");
    }

    #[test]
    fn guidance_for_an_on_demand_tool_is_only_what_the_prompt_does_not_say() {
        let prompts = super::PromptRegistry::new();
        prompts.contribute("persona", 0, "fixed");
        prompts.contribute_live(
            "rules",
            1,
            std::sync::Arc::new(|loaded| {
                let mut text = "always".to_string();
                if loaded.iter().any(|name| name == "team") {
                    text.push_str("\nwith team");
                }
                Some(text)
            }),
        );
        prompts.contribute_live(
            "team",
            2,
            std::sync::Arc::new(|loaded| {
                loaded
                    .iter()
                    .any(|name| name == "team")
                    .then(|| "how to run a team".to_string())
            }),
        );
        assert_eq!(prompts.render(), "fixed\n\nalways");
        assert_eq!(
            prompts.guidance_for(&["team".into()]),
            "with team\n\nhow to run a team"
        );
        assert_eq!(prompts.guidance_for(&["debug".into()]), "");
        assert_eq!(
            prompts.render(),
            "fixed\n\nalways",
            "the prompt is unchanged"
        );
    }
}

plexus_service!(ShellExecutionSvc => dyn atomcode_capabilities::tools::bash::ShellExecutionObserver, "shell-execution-observer", Seam, "Read-only foreground process completion receipts");
plexus_service!(ShellTimeoutSvc => dyn atomcode_capabilities::tools::bash::TimeoutPolicy, "shell-timeout-policy", Seam, "Whether a command that outlives its timeout is kept as a background job");
