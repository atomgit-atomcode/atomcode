//! Request-only schema selection for MCP tools and the low-frequency built-ins.
//! The admitted tool catalog and native execution/approval path remain
//! authoritative. Selection is derived from the caller's paired search results,
//! so it needs no session state or disk format.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use atomcode_config::config::McpToolSearchMode;
use atomcode_harness::events::{AgentRequest, ModelRequest, ModelResponse, RequestError};
use atomcode_harness::seams::{LlmSvc, McpSvc, SystemPromptSvc, ToolsSvc};
use atomcode_kernel::message::{Message, Role};
use atomcode_kernel::tool::{Tool, ToolContext, ToolDef, ToolResult};
use atomcode_plexus::{Context, Next, Waterfall};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const SEARCH: &str = "mcp_search";

#[derive(Clone, Copy)]
enum Catalog {
    Mcp,
    Builtin,
}
impl Catalog {
    fn search_name(self) -> &'static str {
        match self {
            Self::Mcp => SEARCH,
            Self::Builtin => "builtin_search",
        }
    }
    fn contains(self, name: &str) -> bool {
        match self {
            Self::Mcp => is_mcp(name),
            Self::Builtin => OnDemand::of(name).is_some(),
        }
    }
}

/// Built-ins used in few sessions, whose schemas are sent only once searched for.
/// A tool the model must reach for unprompted (history recall, review, file work)
/// does not belong here: a weak model does not search for what it cannot see. Asked
/// for a project-wide rename without `search_replace` in sight, one edited the files
/// one by one.
struct OnDemand {
    /// What the discovery tool says these are for.
    purpose: &'static str,
    tools: &'static [&'static str],
    /// Extra words that find the group. Descriptions are English only, and a
    /// query often repeats the person's own words.
    keywords: &'static [&'static str],
    /// The tools are steps of one job (an update needs the revision a list
    /// returns), so naming one loads them all.
    together: bool,
    /// What the prompt says about the tools holds before they are loaded too
    /// (how to treat a credential), so it does not wait for the schema.
    always_explained: bool,
}

const ON_DEMAND: &[OnDemand] = &[
    OnDemand {
        purpose: "AtomGit repositories, issues, pull requests and REST API",
        tools: &["atomgit_repo", "atomgit_issue", "atomgit_pr", "atomgit_api"],
        keywords: &[],
        together: false,
        always_explained: true,
    },
    OnDemand {
        purpose: "scheduled tasks that run daily, weekly, hourly or at an interval",
        tools: &[
            "schedule_create",
            "schedule_list",
            "schedule_update",
            "schedule_delete",
        ],
        keywords: &[
            "cron",
            "recurring",
            "automation",
            "定时",
            "计划任务",
            "自动化",
            "每天",
            "每周",
            "每小时",
        ],
        together: true,
        always_explained: false,
    },
    OnDemand {
        purpose: "debugger with breakpoints, stepping, stack and variables",
        tools: &["debug"],
        keywords: &["debugger", "breakpoint", "lldb", "调试", "断点", "单步"],
        together: false,
        always_explained: false,
    },
    OnDemand {
        purpose: "importing and applying patch/diff files",
        tools: &["import_patch", "apply_patch"],
        keywords: &["diff", "补丁"],
        together: true,
        always_explained: false,
    },
    OnDemand {
        purpose: "a team of named child agents that keep working between turns",
        tools: &["team"],
        keywords: &[
            // i18n-exempt: 模型搜工具时用的词，不给人看
            "teammate", "delegate", "member", "agents", "团队", "成员", "协作", "分工",
        ],
        together: false,
        always_explained: false,
    },
    OnDemand {
        purpose: "the call graph: who calls a symbol, what it calls, what a file's change affects",
        tools: &[
            "trace_callers",
            "trace_callees",
            "trace_chain",
            "blast_radius",
            "file_dependencies",
        ],
        keywords: &[
            "caller",
            "callee",
            "call graph",
            "impact",
            "depend",
            "调用",
            "影响", // i18n-exempt: 模型搜工具时用的词，不给人看
            "依赖",
        ],
        together: true,
        always_explained: false,
    },
    OnDemand {
        purpose: "past sessions: list them, read one the user refers to",
        tools: &["list_sessions", "session_reference"],
        // i18n-exempt: 模型搜工具时用的词，不给人看
        keywords: &["history", "conversation", "会话", "历史"],
        together: false,
        always_explained: false,
    },
];

impl OnDemand {
    fn of(name: &str) -> Option<&'static Self> {
        ON_DEMAND.iter().find(|group| group.tools.contains(&name))
    }
}
const DEFAULT_MATCHES: usize = 8;
const MAX_MATCHES: usize = 32;
const DESCRIPTION_CHARS: usize = 240;

fn is_mcp(name: &str) -> bool {
    name.starts_with("mcp__")
}

/// JSON bytes / 4 is a size estimate, not provider billing/tokenization. Use the
/// live caller's model (including delegated realms), with a documented fallback.
fn schema_budget(window: u32) -> usize {
    let window = if window == 0 { 128_000 } else { window };
    (window.max(1_024) / 10) as usize * 4
}

/// Words that carry no retrieval signal. They still match a tool NAME (a tool may
/// legitimately be called `noop`), but a DESCRIPTION hit on them proved worthless:
/// `no` occurs inside "not"/"none", so a nonsense query matched 40 tools.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "any", "are", "as", "at", "be", "by", "for", "from", "has", "have", "in",
    "is", "it", "its", "no", "not", "of", "on", "or", "such", "that", "the", "this", "to", "with",
];

/// Shortest term allowed to score through a description hit.
const MIN_DESCRIPTION_TERM: usize = 3;

fn is_content_term(term: &str) -> bool {
    // Two characters are a word in Chinese or Japanese.
    let shortest = if term.is_ascii() {
        MIN_DESCRIPTION_TERM
    } else {
        2
    };
    term.chars().count() >= shortest && !STOPWORDS.contains(&term)
}

/// The words of a query. Chinese and Japanese put no spaces between theirs, so a run of
/// them is searched for by its pairs of characters as well.
fn query_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for word in query.split_whitespace().map(str::to_lowercase) {
        let chars: Vec<char> = word.chars().collect();
        for run in chars.chunk_by(|a, b| is_unspaced(*a) == is_unspaced(*b)) {
            terms.push(run.iter().collect());
            if is_unspaced(run[0]) && run.len() > 2 {
                terms.extend(run.windows(2).map(|pair| pair.iter().collect::<String>()));
            }
        }
    }
    terms
}

fn is_unspaced(ch: char) -> bool {
    matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}')
}

fn schema_bytes(tool: &ToolDef) -> usize {
    // ToolDef contains only JSON values and strings: serialization cannot fail.
    serde_json::to_vec(tool)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX)
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SearchArgs {
    query: String,
    limit: Option<usize>,
    offset: usize,
}

#[derive(Serialize)]
struct Match {
    name: String,
    description: String,
    schema_bytes: usize,
    loaded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

#[derive(Serialize, Deserialize)]
struct Selection {
    loaded_tools: Vec<String>,
}

#[cfg(test)]
fn search(tools: &[ToolDef], args: SearchArgs, budget: usize) -> Value {
    search_in(tools, args, budget, Catalog::Mcp)
}
fn search_in(tools: &[ToolDef], args: SearchArgs, budget: usize, catalog: Catalog) -> Value {
    // A named built-in is a deliberate selection, not a keyword to match in
    // other tools' cross-references. Keep MCP's existing keyword semantics.
    let named = match catalog {
        Catalog::Builtin => args
            .query
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_' && ch != '-')
            .map(str::to_lowercase)
            // `debug` is also an ordinary word: "debug the atomgit issue" names
            // no tool. It still ranks first as a keyword.
            .filter(|name| name.contains('_'))
            .filter_map(|name| {
                let group = OnDemand::of(&name)?;
                Some(if group.together {
                    group.tools.iter().map(|tool| tool.to_string()).collect()
                } else {
                    vec![name]
                })
            })
            .flatten()
            .collect::<BTreeSet<_>>(),
        Catalog::Mcp => BTreeSet::new(),
    };
    let terms = query_terms(&args.query);
    let mut ranked = tools
        .iter()
        .filter(|tool| catalog.contains(&tool.name))
        .filter(|tool| named.is_empty() || named.contains(&tool.name))
        .filter_map(|tool| {
            let name = tool.name.to_lowercase();
            let description = tool.description.to_lowercase();
            let keywords = match catalog {
                Catalog::Builtin => OnDemand::of(&tool.name).map_or(&[][..], |g| g.keywords),
                Catalog::Mcp => &[],
            };
            let score = terms
                .iter()
                .map(|term| {
                    if name == *term {
                        100
                    } else if name.contains(term)
                        || keywords.iter().any(|keyword| term.contains(keyword))
                    {
                        10
                    } else if is_content_term(term) && description.contains(term) {
                        1
                    } else {
                        0
                    }
                })
                .sum::<usize>();
            (!named.is_empty() || terms.is_empty() || score > 0).then_some((score, tool))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|(a_score, a), (b_score, b)| {
        b_score.cmp(a_score).then_with(|| a.name.cmp(&b.name))
    });
    // The top score lets a caller (and the smoke test) tell "nothing matched" from
    // "fuzzy fallback matched by accident" without eyeballing the hit list.
    let best_score = ranked.first().map(|(score, _)| *score).unwrap_or(0);
    let total = ranked.len();
    let limit = args.limit.unwrap_or(DEFAULT_MATCHES).clamp(1, MAX_MATCHES);
    let mut remaining = budget;
    let matches = ranked.into_iter().skip(args.offset).take(limit).map(|(_, tool)| {
        let bytes = schema_bytes(tool);
        let loaded = bytes <= remaining;
        if loaded { remaining -= bytes; }
        Match {
            name: tool.name.clone(),
            description: tool.description.chars().take(DESCRIPTION_CHARS).collect(),
            schema_bytes: bytes,
            loaded,
            reason: (!loaded).then_some(match catalog {
                Catalog::Mcp => "schema exceeds the remaining load budget; search more narrowly or use limit=1; tools.mcp.tool_search=off restores eager loading",
                Catalog::Builtin => "schema exceeds the remaining load budget; search more narrowly or use limit=1; tools.atomgit.tool_search=false restores eager loading",
            }),
        }
    }).collect::<Vec<_>>();
    let selection = Selection {
        loaded_tools: matches
            .iter()
            .filter(|m| m.loaded)
            .map(|m| m.name.clone())
            .collect(),
    };
    let next = args.offset.saturating_add(matches.len());
    json!({
        "loaded_tools": selection.loaded_tools,
        "matches": matches,
        "total_matches": total,
        "best_score": best_score,
        "next_offset": (next < total).then_some(next),
        "schema_budget_bytes": budget,
        "instruction": match catalog {
            Catalog::Mcp => "Only loaded_tools will have full schemas in the next model request. Call those tools by their original names with their declared arguments. Each successful search replaces the previous selection.",
            Catalog::Builtin => "loaded_tools will have full schemas from the next model request on. Call those tools by their original names with their declared arguments. Tools loaded by earlier searches stay loaded while the schema budget allows.",
        }
    })
}

/// Only successful results paired with a real search call select schemas. User
/// text and results of another tool cannot manufacture selection.
///
/// An MCP search replaces the selection before it: those catalogs are large. The
/// built-in one is small, so its selections add up — a session that debugs and
/// then schedules keeps both. Most recent first, which is who keeps the budget.
#[cfg(test)]
fn selected_names(messages: &[Message]) -> BTreeSet<String> {
    selected_in(messages, Catalog::Mcp).into_iter().collect()
}
fn selected_in(messages: &[Message], catalog: Catalog) -> Vec<String> {
    let mut calls = HashSet::new();
    let mut selected: Vec<String> = Vec::new();
    for message in messages {
        if message.role == Role::Assistant {
            calls.extend(
                message
                    .tool_calls
                    .iter()
                    .filter(|call| call.name == catalog.search_name())
                    .map(|call| call.id.as_str()),
            );
        } else if message.role == Role::Tool
            && !message.is_error
            && message
                .tool_call_id
                .as_deref()
                .is_some_and(|id| calls.remove(id))
        {
            if let Ok(selection) = serde_json::from_str::<Selection>(&message.text) {
                let mut latest = selection
                    .loaded_tools
                    .into_iter()
                    .filter(|name| catalog.contains(name))
                    .take(MAX_MATCHES)
                    .collect::<Vec<_>>();
                if let Catalog::Builtin = catalog {
                    selected.retain(|name| !latest.contains(name));
                    latest.append(&mut selected);
                }
                selected = latest;
            }
        }
    }
    selected
}

#[cfg(test)]
fn project(request: &mut ModelRequest, mode: McpToolSearchMode, window: u32) {
    project_in(request, mode, window, Catalog::Mcp)
}
fn log_projection_result(
    request: &ModelRequest,
    catalog: Catalog,
    admitted_tools: usize,
    admitted_schema_bytes: usize,
    retained_tools: usize,
    retained_schema_bytes: usize,
) {
    tracing::info!(
        turn = request.turn,
        round = request.round,
        catalog = catalog.search_name(),
        admitted_tools,
        admitted_schema_bytes,
        retained_tools,
        retained_schema_bytes,
        hidden_tools = admitted_tools.saturating_sub(retained_tools),
        hidden_schema_bytes = admitted_schema_bytes.saturating_sub(retained_schema_bytes),
        "Tool schema projection result (ToolDef JSON bytes, not provider wire bytes or tokens)"
    );
}

fn project_in(request: &mut ModelRequest, mode: McpToolSearchMode, window: u32, catalog: Catalog) {
    // A policy or switch can disable search itself. Preserve usable eager tools
    // in that case rather than hide every schema behind an unavailable door.
    let can_search = request
        .tools
        .iter()
        .any(|tool| tool.name == catalog.search_name());
    let budget = schema_budget(window);
    let admitted_schema_bytes = request
        .tools
        .iter()
        .filter(|tool| catalog.contains(&tool.name))
        .fold(0usize, |sum, tool| sum.saturating_add(schema_bytes(tool)));
    let admitted_tools = request
        .tools
        .iter()
        .filter(|tool| catalog.contains(&tool.name))
        .count();
    let deferred = can_search
        && match mode {
            McpToolSearchMode::Off => false,
            McpToolSearchMode::On => true,
            McpToolSearchMode::Auto => admitted_schema_bytes > budget,
        };
    tracing::info!(turn = request.turn, round = request.round, mode = ?mode,
        context_window = window, schema_budget_bytes = budget, admitted_schema_bytes,
        admitted_tools, search_available = can_search, deferred,
        catalog = catalog.search_name(), "{}", match catalog { Catalog::Mcp => "MCP schema projection decision (JSON bytes, not tokens)", Catalog::Builtin => "Builtin schema projection decision (JSON bytes, not tokens)" });
    if !deferred {
        // Keep the small discovery tool in auto mode, even for eager catalogs.
        // This also makes retrying an already-projected request idempotent.
        log_projection_result(
            request,
            catalog,
            admitted_tools,
            admitted_schema_bytes,
            admitted_tools,
            admitted_schema_bytes,
        );
        return;
    }
    if let Catalog::Builtin = catalog {
        // Derived from this request's admitted catalog; never advertise denied tools.
        let names = ON_DEMAND
            .iter()
            .filter_map(|group| {
                let admitted = group
                    .tools
                    .iter()
                    .copied()
                    .filter(|name| request.tools.iter().any(|t| t.name == *name))
                    .collect::<Vec<_>>();
                (!admitted.is_empty())
                    .then(|| format!("{} ({})", group.purpose, admitted.join(", ")))
            })
            .collect::<Vec<_>>()
            .join("; ");
        if let Some(discovery) = request
            .tools
            .iter_mut()
            .find(|t| t.name == catalog.search_name())
        {
            if !discovery.description.contains(" Available: ") {
                discovery.description = format!(
                    "{} Available: {}.",
                    SearchTool(catalog).description(),
                    names
                );
            }
        }
    }
    let mut remaining = budget;
    let mut retained = HashSet::new();
    for name in selected_in(&request.messages, catalog) {
        let Some(tool) = request.tools.iter().find(|tool| tool.name == name) else {
            continue;
        };
        let bytes = schema_bytes(tool);
        if bytes <= remaining {
            remaining -= bytes;
            retained.insert(name);
        }
    }
    let retained_tools = retained.len();
    request
        .tools
        .retain(|tool| !catalog.contains(&tool.name) || retained.contains(&tool.name));
    log_projection_result(
        request,
        catalog,
        admitted_tools,
        admitted_schema_bytes,
        retained_tools,
        budget - remaining,
    );
}

/// With no MCP server at all there is nothing `mcp_search` could find.
fn drop_idle_mcp_search(request: &mut ModelRequest, servers_configured: bool) {
    if !servers_configured && !request.tools.iter().any(|tool| is_mcp(&tool.name)) {
        request.tools.retain(|tool| tool.name != SEARCH);
    }
}

struct SearchTool(Catalog);

#[async_trait]
impl Tool for SearchTool {
    fn name(&self) -> &str {
        self.0.search_name()
    }
    fn description(&self) -> &str {
        if let Catalog::Builtin = self.0 {
            return "Load built-in tools left out of this request; they are installed, so search here before calling one unavailable or working around it. Schemas arrive with the NEXT request. Search again after compaction.";
        }
        "Find and load MCP tools by keywords in server/tool names or descriptions. Search before using an external capability whose schema is absent. Empty query browses the catalog; offset pages results. Returns eight matches by default; limit can request up to 32. Full schemas load within the schema byte budget for the NEXT request, replacing the previous selection. Does not execute tools."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type":"object","properties":{
            "query":{"type":"string","description":"Keywords or an exact name; empty lists all"},
            "limit":{"type":"integer","minimum":1,"maximum":32,"default":8},
            "offset":{"type":"integer","minimum":0}
        },"required":["query"],"additionalProperties":false})
    }
    fn read_only_hint(&self) -> bool {
        true
    }
    fn self_bounds_output(&self) -> bool {
        true
    }
    async fn execute(&self, args: &str, _ctx: &ToolContext) -> ToolResult {
        let args = match serde_json::from_str::<SearchArgs>(args) {
            Ok(args) if args.query.chars().count() <= 512 => args,
            _ => return ToolResult {
                is_error: true,
                content:
                    "Expected query (at most 512 characters), optional limit (1..32), and offset."
                        .into(),
                ..Default::default()
            },
        };
        let Some(ctx) = atomcode_harness::agent::current() else {
            return ToolResult {
                is_error: true,
                content: "Tool search requires a running agent context.".into(),
                ..Default::default()
            };
        };
        let Some(tools) = ctx.service::<ToolsSvc>() else {
            return ToolResult {
                is_error: true,
                content: "No tool catalog is mounted for this agent.".into(),
                ..Default::default()
            };
        };
        let window = ctx
            .service::<LlmSvc>()
            .map(|model| model.context_window())
            .unwrap_or(0);
        let mut found = search_in(&tools.defs(), args, schema_budget(window), self.0);
        if let Some(prompts) = ctx.service::<SystemPromptSvc>() {
            let loaded: Vec<String> =
                serde_json::from_value(found["loaded_tools"].clone()).unwrap_or_default();
            let guidance = prompts.guidance_for(&loaded);
            if !guidance.is_empty() {
                found["guidance"] = guidance.into();
            }
        }
        ToolResult {
            content: found.to_string(),
            ..Default::default()
        }
    }
}

struct ProjectSchemas {
    ctx: Context,
    mode: McpToolSearchMode,
    catalog: Catalog,
}

#[async_trait]
impl Waterfall<AgentRequest> for ProjectSchemas {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        let ctx = atomcode_harness::agent::scoped(&self.ctx);
        let window = ctx
            .service::<LlmSvc>()
            .map(|model| model.context_window())
            .unwrap_or(0);
        if let Catalog::Mcp = self.catalog {
            // A server still connecting, or one that failed, is a reason to keep
            // the door: its tools may be in the next request.
            let configured = match ctx.service::<McpSvc>() {
                Some(registry) => !registry.server_statuses().await.is_empty(),
                None => false,
            };
            drop_idle_mcp_search(req, configured);
        }
        project_in(req, self.mode, window, self.catalog);
        next.run(req).await
    }
}

pub(crate) fn mount(ctx: &Context, mode: McpToolSearchMode) -> Result<(), String> {
    if mode == McpToolSearchMode::Off {
        return Ok(());
    }
    atomcode_harness::plugins::tools::mount(ctx, vec![Arc::new(SearchTool(Catalog::Mcp))])?;
    let _ = ctx.on_waterfall::<AgentRequest>(
        Arc::new(ProjectSchemas {
            ctx: ctx.clone(),
            mode,
            catalog: Catalog::Mcp,
        }),
        true,
    );
    Ok(())
}

/// Request projection has its own row, independent of MCP availability.
pub(crate) struct BuiltinSearchPlugin;
#[async_trait]
impl atomcode_plexus::Plugin for BuiltinSearchPlugin {
    fn name(&self) -> &'static str {
        "builtin-tool-search"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        #[derive(Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Config {
            enabled: bool,
        }
        impl Default for Config {
            fn default() -> Self {
                Self { enabled: true }
            }
        }
        let config: Config = if config.is_null() {
            Config::default()
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| format!("bad builtin discovery config: {e}"))?
        };
        if !config.enabled {
            return Ok(());
        }
        // Host tools precede this row. Do not add an empty discovery door to
        // embeddings, feature-disabled builds or agents with no admitted on-demand tools.
        let tools = ctx
            .service::<ToolsSvc>()
            .ok_or("builtin discovery requires tools")?;
        if !tools
            .defs()
            .iter()
            .any(|tool| Catalog::Builtin.contains(&tool.name))
        {
            return Ok(());
        }
        atomcode_harness::plugins::tools::mount(ctx, vec![Arc::new(SearchTool(Catalog::Builtin))])?;
        tools.send_on_demand(
            Catalog::Builtin.search_name(),
            ON_DEMAND
                .iter()
                .filter(|group| !group.always_explained)
                .flat_map(|group| group.tools)
                .map(|name| name.to_string()),
        );
        let _ = ctx.effect(move || tools.send_all());
        let _ = ctx.on_waterfall::<AgentRequest>(
            Arc::new(ProjectSchemas {
                ctx: ctx.clone(),
                mode: McpToolSearchMode::On,
                catalog: Catalog::Builtin,
            }),
            true,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::provider::ChatOptions;
    use atomcode_kernel::tool::ToolCall;

    /// `no`/`such` are stopwords that occur inside ordinary English descriptions
    /// ("not", "none"), so a description hit on them made a meaningless query look
    /// like it matched 40 tools. Only name hits may count for such terms.
    #[test]
    fn stopword_and_short_terms_do_not_match_by_description() {
        let tools = vec![ToolDef {
            name: "mcp__x__alpha".into(),
            description: "does not support none of such things".into(),
            parameters: json!({"type":"object","properties":{}}),
        }];
        let out = search(
            &tools,
            SearchArgs {
                query: "no such".into(),
                limit: None,
                offset: 0,
            },
            200_000,
        );
        assert_eq!(out["total_matches"], 0, "{}", out);
        assert_eq!(out["best_score"], 0, "{}", out);
    }

    #[test]
    fn content_term_still_matches_by_description() {
        let tools = vec![ToolDef {
            name: "mcp__x__wiki".into(),
            description: "read and write confluence pages".into(),
            parameters: json!({"type":"object","properties":{}}),
        }];
        let out = search(
            &tools,
            SearchArgs {
                query: "confluence".into(),
                limit: None,
                offset: 0,
            },
            200_000,
        );
        assert_eq!(out["total_matches"], 1, "{}", out);
        assert!(
            out["best_score"].as_u64().unwrap() > 0,
            "a real content term must still score: {}",
            out
        );
    }

    fn tool(name: &str, padding: usize) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: format!("{name} decompile inspect instructions"),
            parameters: json!({"type":"object","properties":{"address":{"type":"string","description":"x".repeat(padding)}}}),
        }
    }
    fn request(tools: Vec<ToolDef>, messages: Vec<Message>) -> ModelRequest {
        ModelRequest {
            tools,
            messages,
            options: ChatOptions::default(),
            turn: 1,
            round: 1,
            answering_a_nudge: false,
            omitted_reasoning_rounds: Vec::new(),
            empty_bad_requests: 0,
            images: Default::default(),
        }
    }
    fn discovery() -> ToolDef {
        ToolDef {
            name: SEARCH.into(),
            description: SearchTool(Catalog::Mcp).description().into(),
            parameters: SearchTool(Catalog::Mcp).parameters_schema(),
        }
    }
    fn pair(id: &str, name: &str, result: Value) -> Vec<Message> {
        vec![
            Message::assistant(
                "",
                vec![ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: "{}".into(),
                }],
            ),
            Message::tool_result(id, result.to_string(), false),
        ]
    }

    #[test]
    fn default_mode_defers_moderate_catalogs_on_a_million_token_model() {
        let mut tools = (0..34)
            .map(|i| tool(&format!("mcp__pilot__tool_{i:02}"), 1500))
            .collect::<Vec<_>>();
        tools.push(discovery());
        tools.push(tool("read_file", 0));
        let original = request(tools.clone(), vec![Message::user("inspect")]);
        let mut auto = original.clone();
        project(&mut auto, McpToolSearchMode::Auto, 1_000_000);
        assert_eq!(
            auto.tools.len(),
            tools.len(),
            "auto retains its existing threshold"
        );
        let mut off = original.clone();
        project(&mut off, McpToolSearchMode::Off, 1_000_000);
        assert_eq!(off.tools.len(), tools.len());
        let mut first = original.clone();
        project(&mut first, McpToolSearchMode::default(), 1_000_000);
        assert_eq!(
            first
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            vec![SEARCH, "read_file"]
        );
        let eager_bytes = serde_json::to_vec(&original.tools).unwrap().len();
        let lazy_bytes = serde_json::to_vec(&first.tools).unwrap().len();
        assert!(
            lazy_bytes * 10 < eager_bytes,
            "schema reduction: {eager_bytes} -> {lazy_bytes}"
        );
        let found = search(
            &tools,
            SearchArgs {
                query: "mcp__pilot__tool_17".into(),
                limit: Some(1),
                ..Default::default()
            },
            schema_budget(1_000_000),
        );
        let mut next = request(tools.clone(), pair("pilot-search", SEARCH, found));
        project(&mut next, McpToolSearchMode::On, 1_000_000);
        let loaded = next
            .tools
            .iter()
            .find(|tool| tool.name == "mcp__pilot__tool_17")
            .unwrap();
        assert_eq!(
            serde_json::to_value(loaded).unwrap(),
            serde_json::to_value(&tools[17]).unwrap()
        );
        assert!(next.tools.iter().any(|tool| tool.name == "read_file"));
        assert_eq!(
            next.tools.iter().filter(|tool| is_mcp(&tool.name)).count(),
            1
        );
    }

    #[test]
    fn a_large_catalog_is_lazy_and_only_search_matches_load_next_request() {
        let mut tools = (0..34)
            .map(|i| tool(&format!("mcp__rea__tool_{i:02}"), 12_000))
            .collect::<Vec<_>>();
        tools.push(discovery());
        tools.push(tool("read_file", 0));
        let mut first = request(tools.clone(), vec![Message::user("inspect a binary")]);
        project(&mut first, McpToolSearchMode::Auto, 128_000);
        assert_eq!(
            first
                .tools
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            vec![SEARCH, "read_file"]
        );
        assert!(serde_json::to_vec(&first.tools).unwrap().len() < 2_048);
        let found = search(
            &tools,
            SearchArgs {
                query: "mcp__rea__tool_17".into(),
                limit: Some(1),
                ..Default::default()
            },
            schema_budget(128_000),
        );
        assert_eq!(found["loaded_tools"], json!(["mcp__rea__tool_17"]));
        assert!(
            found.to_string().len() < 2_048,
            "search must never write the complete schema into history"
        );
        let mut next = request(tools, pair("search1", SEARCH, found));
        project(&mut next, McpToolSearchMode::Auto, 128_000);
        assert!(next
            .tools
            .iter()
            .any(|t| t.name == "mcp__rea__tool_17" && t.parameters.to_string().len() > 12_000));
        assert_eq!(next.tools.iter().filter(|t| is_mcp(&t.name)).count(), 1);
        let before_retry = next.tools.clone();
        project(&mut next, McpToolSearchMode::Auto, 128_000);
        assert_eq!(next.tools, before_retry);
    }

    #[test]
    fn small_catalogs_and_explicit_off_keep_all_schemas() {
        for mode in [McpToolSearchMode::Auto, McpToolSearchMode::Off] {
            let original = tool("mcp__docs__read", 0);
            let mut req = request(vec![original.clone(), discovery()], vec![]);
            project(&mut req, mode, 128_000);
            assert!(req.tools.contains(&original));
        }
        let mut req = request(vec![tool("mcp__docs__read", 100_000)], vec![]);
        let original = req.tools.clone();
        project(&mut req, McpToolSearchMode::On, 128_000);
        assert_eq!(
            req.tools, original,
            "excluded search cannot strand MCP tools"
        );
    }

    #[test]
    fn search_is_paged_bounded_and_never_truncates_an_oversized_schema() {
        let tools = (0..34)
            .map(|i| tool(&format!("mcp__rea__{i:02}"), 200))
            .collect::<Vec<_>>();
        let result = search(
            &tools,
            SearchArgs {
                limit: Some(5),
                offset: 5,
                ..Default::default()
            },
            100_000,
        );
        assert_eq!(result["matches"].as_array().unwrap().len(), 5);
        assert_eq!(result["matches"][0]["name"], "mcp__rea__05");
        assert_eq!(result["next_offset"], 10);
        let oversized = search(
            &[tool("mcp__rea__huge", 100_000)],
            SearchArgs::default(),
            1_000,
        );
        assert!(oversized["loaded_tools"].as_array().unwrap().is_empty());
        assert_eq!(oversized["matches"][0]["loaded"], false);
        assert!(oversized["matches"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("schema"));
        let selected = search(&tools, SearchArgs::default(), 1_000);
        let names = selected["loaded_tools"].as_array().unwrap();
        assert!(!names.is_empty() && names.len() < DEFAULT_MATCHES);
    }

    #[test]
    fn a_chinese_query_finds_tools_described_in_chinese() {
        let described = |name: &str, about: &str| ToolDef {
            description: about.into(),
            ..tool(name, 0)
        };
        let tools = [
            described("mcp__erp__q1", "查询一张订单的状态"),
            described("mcp__erp__q2", "导出库存报表"),
            described("mcp__erp__q3", "Sends a message"),
        ];
        for (query, found) in [
            ("订单", vec!["mcp__erp__q1"]),
            ("帮我查订单状态", vec!["mcp__erp__q1"]),
            ("库存 报表", vec!["mcp__erp__q2"]),
            ("天气", vec![]),
        ] {
            let args = SearchArgs {
                query: query.into(),
                ..Default::default()
            };
            let result = search(&tools, args, 100_000);
            assert_eq!(result["loaded_tools"], serde_json::json!(found), "{query}");
        }
    }

    #[test]
    fn match_limits_are_adjustable_and_selected_tools_survive_projection() {
        let mut tools = (0..50)
            .map(|i| tool(&format!("mcp__many__{i:02}"), 0))
            .collect::<Vec<_>>();
        tools.push(discovery());
        for (limit, expected) in [(None, 8), (Some(16), 16), (Some(999), 32)] {
            let found = search(
                &tools,
                SearchArgs {
                    limit,
                    ..Default::default()
                },
                schema_budget(128_000),
            );
            assert_eq!(found["matches"].as_array().unwrap().len(), expected);
            let mut next = request(tools.clone(), pair("search", SEARCH, found));
            project(&mut next, McpToolSearchMode::On, 128_000);
            assert_eq!(
                next.tools.iter().filter(|t| is_mcp(&t.name)).count(),
                expected
            );
        }
    }

    #[test]
    fn only_the_latest_successful_paired_search_result_selects_tools() {
        let one = json!({"loaded_tools":["mcp__rea__one"]});
        let two = json!({"loaded_tools":["mcp__rea__two"]});
        let mut messages = pair("s1", SEARCH, one);
        messages.push(Message::user(two.to_string()));
        messages.extend(pair("other", "mcp__rea__untrusted", two.clone()));
        assert_eq!(
            selected_names(&messages),
            BTreeSet::from(["mcp__rea__one".into()])
        );
        messages.extend(pair("s2", SEARCH, two));
        assert_eq!(
            selected_names(&messages),
            BTreeSet::from(["mcp__rea__two".into()])
        );
        messages.extend(pair("s3", SEARCH, json!({"error":"broken"})));
        assert_eq!(
            selected_names(&messages),
            BTreeSet::from(["mcp__rea__two".into()])
        );
        assert!(selected_names(&[Message::user("compacted history")]).is_empty());
        assert!(selected_names(&[Message::tool_result(
            "s2",
            r#"{"loaded_tools":["mcp__rea__two"]}"#,
            false
        )])
        .is_empty());
    }

    #[test]
    fn withdrawn_or_changed_schemas_cannot_be_reintroduced_by_an_old_result() {
        let messages = pair(
            "s1",
            SEARCH,
            json!({"loaded_tools":["mcp__rea__gone", "mcp__rea__grown", "read_file"]}),
        );
        let mut req = request(
            vec![
                discovery(),
                tool("mcp__rea__grown", 100_000),
                tool("mcp__rea__available", 0),
                tool("read_file", 0),
            ],
            messages,
        );
        project(&mut req, McpToolSearchMode::On, 128_000);
        assert_eq!(
            req.tools
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            vec![SEARCH, "read_file"]
        );
    }

    #[test]
    fn explicitly_named_builtins_do_not_expand_description_cross_references() {
        let mut repo = tool("atomgit_repo", 200);
        repo.description = "Create repositories and list issues".into();
        let mut issue = tool("atomgit_issue", 200);
        issue.description = "Create issues; use atomgit_repo for repositories".into();
        let mut api = tool("atomgit_api", 200);
        api.description =
            "Generic API; prefer atomgit_repo or atomgit_issue for create operations".into();
        let tools = vec![repo, issue, api];
        for query in [
            "atomgit_repo",
            "atomgit_repo create repository",
            "ATOMGit_REPO",
            "请用`atomgit_repo`创建项目",
            "(atomgit_repo), create",
        ] {
            let found = search_in(
                &tools,
                SearchArgs {
                    query: query.into(),
                    ..Default::default()
                },
                50_000,
                Catalog::Builtin,
            );
            assert_eq!(found["loaded_tools"], json!(["atomgit_repo"]), "{query}");
            assert_eq!(found["total_matches"], 1);
        }
        let found = search_in(
            &tools,
            SearchArgs {
                query: "atomgit_repo,atomgit_issue".into(),
                ..Default::default()
            },
            50_000,
            Catalog::Builtin,
        );
        let mut names = found["loaded_tools"].as_array().unwrap().clone();
        names.sort_by_key(|v| v.as_str().unwrap().to_string());
        assert_eq!(names, vec![json!("atomgit_issue"), json!("atomgit_repo")]);
        let paged = search_in(
            &tools,
            SearchArgs {
                query: "atomgit_repo atomgit_issue".into(),
                limit: Some(1),
                ..Default::default()
            },
            50_000,
            Catalog::Builtin,
        );
        assert_eq!(paged["matches"].as_array().unwrap().len(), 1);
        assert_eq!(paged["next_offset"], 1);
        for query in ["", "create"] {
            let found = search_in(
                &tools,
                SearchArgs {
                    query: query.into(),
                    ..Default::default()
                },
                50_000,
                Catalog::Builtin,
            );
            assert_eq!(
                found["total_matches"], 3,
                "keyword search and browsing remain broad"
            );
        }
        let denied = search_in(
            &tools[1..],
            SearchArgs {
                query: "atomgit_repo".into(),
                ..Default::default()
            },
            50_000,
            Catalog::Builtin,
        );
        assert_eq!(
            denied["loaded_tools"],
            json!([]),
            "missing named tools must not be substituted"
        );
        let oversized = search_in(
            &tools,
            SearchArgs {
                query: "atomgit_repo".into(),
                ..Default::default()
            },
            1,
            Catalog::Builtin,
        );
        assert_eq!(oversized["total_matches"], 1);
        assert_eq!(oversized["loaded_tools"], json!([]));
        // MCP keeps its established fuzzy name/description matching.
        let mut mcp_api = tool("mcp__service__api", 0);
        mcp_api.description = "Use mcp__service__repo to create repositories".into();
        let mcp = search(
            &[tool("mcp__service__repo", 0), mcp_api],
            SearchArgs {
                query: "mcp__service__repo".into(),
                ..Default::default()
            },
            50_000,
        );
        assert_eq!(mcp["total_matches"], 2);
    }

    fn builtins() -> Vec<ToolDef> {
        let mut tools = ON_DEMAND
            .iter()
            .flat_map(|group| group.tools)
            .map(|name| ToolDef {
                name: name.to_string(),
                description: "x".into(),
                parameters: json!({"type":"object","properties":{}}),
            })
            .collect::<Vec<_>>();
        tools.push(ToolDef {
            name: Catalog::Builtin.search_name().into(),
            description: SearchTool(Catalog::Builtin).description().into(),
            parameters: SearchTool(Catalog::Builtin).parameters_schema(),
        });
        tools
    }
    fn found(query: &str) -> Vec<String> {
        let result = search_in(
            &builtins(),
            SearchArgs {
                query: query.into(),
                ..Default::default()
            },
            50_000,
            Catalog::Builtin,
        );
        let mut names: Vec<String> =
            serde_json::from_value(result["loaded_tools"].clone()).unwrap();
        names.sort();
        names
    }

    #[test]
    fn on_demand_builtins_are_found_in_the_persons_words() {
        let schedule = [
            "schedule_create",
            "schedule_delete",
            "schedule_list",
            "schedule_update",
        ];
        for query in ["定时任务", "创建每天运行的任务", "cron", "schedule"] {
            assert_eq!(found(query), schedule, "{query}");
        }
        for query in ["断点调试", "breakpoint", "debug"] {
            assert_eq!(found(query), ["debug"], "{query}");
        }
        for query in ["应用补丁", "patch"] {
            assert_eq!(found(query), ["apply_patch", "import_patch"], "{query}");
        }
        for query in ["组一个团队分工", "teammate", "team"] {
            assert_eq!(found(query), ["team"], "{query}");
        }
        for query in ["谁调用了这个函数", "callers", "blast_radius"] {
            assert_eq!(found(query).len(), 5, "{query}");
        }
        for query in ["历史会话", "session_reference"] {
            assert!(
                found(query).contains(&"session_reference".to_string()),
                "{query}"
            );
        }
    }

    #[test]
    fn naming_one_step_of_a_job_loads_the_steps_it_depends_on() {
        assert_eq!(found("apply_patch"), ["apply_patch", "import_patch"]);
        assert_eq!(found("schedule_update").len(), 4);
        assert_eq!(found("atomgit_pr"), ["atomgit_pr"]);
    }

    #[test]
    fn a_tool_name_that_is_an_ordinary_word_does_not_hide_the_other_matches() {
        let names = found("debug atomgit issue");
        assert!(names.contains(&"debug".into()), "{names:?}");
        assert!(names.contains(&"atomgit_issue".into()), "{names:?}");
    }

    #[test]
    fn builtin_selections_add_up_and_the_latest_keeps_the_budget() {
        let builtin = Catalog::Builtin;
        let select =
            |id: &str, name: &str| pair(id, builtin.search_name(), json!({"loaded_tools":[name]}));
        let mut messages = select("a", "debug");
        messages.extend(select("b", "schedule_list"));
        let offered = |tools: Vec<ToolDef>, window| {
            let mut req = request(tools, messages.clone());
            project_in(&mut req, McpToolSearchMode::On, window, builtin);
            req.tools
                .into_iter()
                .map(|t| t.name)
                .filter(|name| builtin.contains(name))
                .collect::<Vec<_>>()
        };
        assert_eq!(offered(builtins(), 128_000), ["schedule_list", "debug"]);
        // Room for one: `debug` comes first in the catalog, `schedule_list` was
        // asked for last.
        let large = vec![
            tool("debug", 300),
            tool("schedule_list", 300),
            builtins().pop().unwrap(),
        ];
        assert_eq!(offered(large, 1_400), ["schedule_list"]);
    }

    #[test]
    fn mcp_search_is_offered_only_when_there_is_a_server_to_search() {
        let offered = |tools: Vec<ToolDef>, configured| {
            let mut req = request(tools, vec![]);
            drop_idle_mcp_search(&mut req, configured);
            req.tools.iter().any(|tool| tool.name == SEARCH)
        };
        assert!(!offered(vec![discovery(), tool("bash", 0)], false));
        assert!(
            offered(vec![discovery()], true),
            "a server still connecting keeps the door open"
        );
        assert!(offered(vec![discovery(), tool("mcp__a__b", 0)], false));
    }

    #[test]
    fn builtin_catalog_is_small_exact_and_independent_of_mcp_selection() {
        let builtin = Catalog::Builtin;
        let discovery = ToolDef {
            name: builtin.search_name().into(),
            description: SearchTool(builtin).description().into(),
            parameters: SearchTool(builtin).parameters_schema(),
        };
        let mut tools = vec![
            discovery,
            super::tests::discovery(),
            tool("bash", 500),
            tool("atomgit_issue", 4500),
            tool("atomgit_pr", 4500),
            tool("atomgit_api", 1500),
            tool("atomgit_repo", 1500),
            tool("atomgit_other", 0),
            tool("mcp__docs__read", 500),
        ];
        let original = tools.clone();
        let mut first = request(tools.clone(), vec![]);
        project_in(&mut first, McpToolSearchMode::On, 128_000, builtin);
        assert_eq!(
            first
                .tools
                .iter()
                .filter(|t| builtin.contains(&t.name))
                .count(),
            0
        );
        let directory = &first
            .tools
            .iter()
            .find(|t| t.name == builtin.search_name())
            .unwrap()
            .description;
        assert!(directory.contains("atomgit_issue") && directory.contains("atomgit_repo"));
        assert!(!directory.contains("atomgit_other"));
        assert!(
            serde_json::to_vec(&first.tools).unwrap().len() + 9000
                < serde_json::to_vec(&original).unwrap().len()
        );
        let retry = first.tools.clone();
        project_in(&mut first, McpToolSearchMode::On, 128_000, builtin);
        assert_eq!(first.tools, retry);
        let found = search_in(
            &tools,
            SearchArgs {
                query: "atomgit_issue".into(),
                limit: Some(1),
                ..Default::default()
            },
            schema_budget(128_000),
            builtin,
        );
        assert_eq!(found["loaded_tools"], json!(["atomgit_issue"]));
        assert!(found.to_string().len() < 1500);
        let mut messages = pair("builtin", builtin.search_name(), found);
        messages.extend(pair(
            "mcp",
            SEARCH,
            json!({"loaded_tools":["mcp__docs__read", "atomgit_pr"]}),
        ));
        let mut next = request(tools.clone(), messages);
        project_in(&mut next, McpToolSearchMode::On, 128_000, builtin);
        project(&mut next, McpToolSearchMode::On, 128_000);
        assert_eq!(
            next.tools
                .iter()
                .filter(|t| builtin.contains(&t.name))
                .cloned()
                .collect::<Vec<_>>(),
            vec![original[3].clone()]
        );
        assert!(next.tools.contains(&original[8]));
        assert!(next.tools.contains(&original[2]));
        assert!(next.tools.contains(&original[7]));
        // Compaction discards selection, not the discovery route.
        next = request(tools.clone(), vec![Message::user("summary")]);
        project_in(&mut next, McpToolSearchMode::On, 128_000, builtin);
        assert_eq!(
            next.tools
                .iter()
                .filter(|t| builtin.contains(&t.name))
                .count(),
            0
        );
        assert!(next.tools.iter().any(|t| t.name == builtin.search_name()));
        // Removed tools cannot be resurrected by a prior result.
        tools.retain(|t| t.name != "atomgit_issue");
        let mut withdrawn = request(
            tools.clone(),
            pair(
                "old",
                builtin.search_name(),
                json!({"loaded_tools":["atomgit_issue"]}),
            ),
        );
        project_in(&mut withdrawn, McpToolSearchMode::On, 128_000, builtin);
        assert!(!withdrawn.tools.iter().any(|t| t.name == "atomgit_issue"));
        assert!(!withdrawn
            .tools
            .iter()
            .find(|t| t.name == builtin.search_name())
            .unwrap()
            .description
            .contains("atomgit_issue"));
        // Policy disabling discovery falls back to usable eager definitions.
        tools.retain(|t| t.name != builtin.search_name());
        let mut no_search = request(tools.clone(), vec![]);
        project_in(&mut no_search, McpToolSearchMode::On, 128_000, builtin);
        assert_eq!(no_search.tools, tools);
        let mut off = request(original.clone(), vec![]);
        project_in(&mut off, McpToolSearchMode::Off, 128_000, builtin);
        assert_eq!(off.tools, original);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn builtin_search_uses_current_child_policy_and_rediscovers_after_compaction() {
        use atomcode_harness::seams::{ToolBox, ToolPolicy};
        use atomcode_plexus::{App, ConfigTree, Layer, Plugin, PluginRegistry};
        let app = App::new(
            PluginRegistry::new(),
            ConfigTree::from_layers(vec![Layer::new()]).unwrap(),
        );
        let root = app.context();
        let parent = Arc::new(ToolBox::new());
        parent
            .register(Arc::new(Stub(tool("atomgit_api", 0))))
            .unwrap();
        let _root = root.provide::<ToolsSvc>(parent).unwrap();
        let child = root.isolate();
        let child_tools = Arc::new(ToolBox::with_policy(ToolPolicy::new(
            vec![],
            vec!["atomgit_pr".into()],
        )));
        for name in ["atomgit_issue", "atomgit_pr", "atomgit_repo"] {
            child_tools.register(Arc::new(Stub(tool(name, 0)))).unwrap();
        }
        child_tools.turn_off("atomgit_repo");
        let _child = child.provide::<ToolsSvc>(child_tools.clone()).unwrap();
        BuiltinSearchPlugin
            .apply(&child, &json!({"enabled": true}))
            .await
            .unwrap();
        let ctx = ToolContext {
            working_dir: Default::default(),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        };
        for _ in 0..2 {
            let result = atomcode_harness::agent::as_agent(
                child.clone(),
                SearchTool(Catalog::Builtin).execute(r#"{"query":""}"#, &ctx),
            )
            .await;
            assert!(!result.is_error, "{}", result.content);
            assert_eq!(
                serde_json::from_str::<Value>(&result.content).unwrap()["loaded_tools"],
                json!(["atomgit_issue"])
            );
        }
        child_tools.unregister("atomgit_issue");
        let result = atomcode_harness::agent::as_agent(
            child.clone(),
            SearchTool(Catalog::Builtin).execute(r#"{"query":""}"#, &ctx),
        )
        .await;
        assert_eq!(
            serde_json::from_str::<Value>(&result.content).unwrap()["loaded_tools"],
            json!([])
        );
        let off = root.isolate();
        let off_tools = Arc::new(ToolBox::new());
        let _off = off.provide::<ToolsSvc>(off_tools.clone()).unwrap();
        BuiltinSearchPlugin
            .apply(&off, &json!({"enabled": false}))
            .await
            .unwrap();
        assert!(!off_tools.defs().iter().any(|t| t.name == "builtin_search"));
    }

    struct Stub(ToolDef);
    #[async_trait]
    impl Tool for Stub {
        fn name(&self) -> &str {
            &self.0.name
        }
        fn description(&self) -> &str {
            &self.0.description
        }
        fn parameters_schema(&self) -> Value {
            self.0.parameters.clone()
        }
        async fn execute(&self, _: &str, _: &ToolContext) -> ToolResult {
            unreachable!("search must not execute MCP tools")
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn searches_obey_child_catalog_policy_and_session_switches() {
        use atomcode_harness::seams::{ToolBox, ToolPolicy};
        use atomcode_plexus::{App, ConfigTree, Layer, PluginRegistry};
        let app = App::new(
            PluginRegistry::new(),
            ConfigTree::from_layers(vec![Layer::new()]).unwrap(),
        );
        let root = app.context();
        let parent = Arc::new(ToolBox::new());
        parent
            .register(Arc::new(Stub(tool("mcp__parent__private", 0))))
            .unwrap();
        let _parent_slot = root.provide::<ToolsSvc>(parent).unwrap();
        let child = root.isolate();
        let child_tools = Arc::new(ToolBox::with_policy(ToolPolicy::new(
            vec![],
            vec!["mcp__child__denied".into()],
        )));
        for name in [
            "mcp__child__read",
            "mcp__child__hidden",
            "mcp__child__denied",
        ] {
            child_tools.register(Arc::new(Stub(tool(name, 0)))).unwrap();
        }
        child_tools.turn_off("mcp__child__hidden");
        let _child_slot = child.provide::<ToolsSvc>(child_tools.clone()).unwrap();
        let tool_ctx = ToolContext {
            working_dir: Default::default(),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        };
        let result = atomcode_harness::agent::as_agent(
            child.clone(),
            SearchTool(Catalog::Mcp).execute(r#"{"query":""}"#, &tool_ctx),
        )
        .await;
        assert!(!result.is_error, "{}", result.content);
        let result: Value = serde_json::from_str(&result.content).unwrap();
        assert_eq!(result["loaded_tools"], json!(["mcp__child__read"]));
        assert_eq!(result["total_matches"], 1);
        child_tools.unregister("mcp__child__read");
        let withdrawn = atomcode_harness::agent::as_agent(
            child,
            SearchTool(Catalog::Mcp).execute(r#"{"query":""}"#, &tool_ctx),
        )
        .await;
        assert_eq!(
            serde_json::from_str::<Value>(&withdrawn.content).unwrap()["loaded_tools"],
            json!([])
        );
    }
}
