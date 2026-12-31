//! A role selects a published MCP query. The connected server's user/driver
//! configuration authorizes it, including after a reconnect or session restore.
use super::{fail, Agent, Arc, Role, Tool, ToolBox, ToolContext, ToolResult, Value};
use async_trait::async_trait;
use atomcode_capabilities::mcp::{
    mcp_tool_full_name, McpRegistry, McpToolAdapter, MAX_MCP_TOOL_NAME_LEN,
};
use atomcode_capabilities::tools::ArtifactStore;
use serde_json::json;

/// Whether `name` is an MCP tool by the name members call it by.
pub(super) fn is_query_name(name: &str) -> bool {
    written_query(name).is_some()
        && name.len() <= MAX_MCP_TOOL_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// The server and tool in `mcp__<server>__<tool>`, split at the first place
/// that leaves neither empty.
fn written_query(name: &str) -> Option<(&str, &str)> {
    let (server, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
    (!server.is_empty() && !tool.is_empty()).then_some((server, tool))
}

/// The name an MCP tool in a role file is called by. A person writes the
/// server as `mcp.json` has it — in Chinese, with spaces, or long — while the
/// tool is published under a name every provider accepts. `None` when `name`
/// is no MCP tool, or is one already.
///
/// An error when the server cannot be told from the tool: a guess that is
/// wrong would leave a denied tool callable.
pub(super) fn published_name(name: &str) -> Result<Option<String>, String> {
    let Some((server, tool)) = written_query(name).filter(|_| !is_query_name(name)) else {
        return Ok(None);
    };
    let after = &name[name.len() - tool.len() - 1..];
    if after.contains("__") {
        return Err(format!(
            "cannot tell the server from the tool in `{name}`; name the server in \
             allowed_mcp_servers and its tools in teamReadOnlyTools instead"
        ));
    }
    Ok(Some(mcp_tool_full_name(server, tool)))
}

/// The MCP tools a member with `role` was meant to have and will not get, each
/// with the reason. It takes both the role's file and the user-level MCP config
/// to give it one, so with either half missing a member simply had no tools and
/// nobody was told why. An empty server list asks for none, and is not reported.
pub(super) fn withheld(
    role: &Role,
    roles: &[Role],
    registry: Option<&McpRegistry>,
    catalog: &ToolBox,
) -> Vec<String> {
    let Some(servers) = &role.allowed_mcp_servers else {
        return registry.map_or_else(Vec::new, |registry| unselected(role, roles, registry));
    };
    if servers.is_empty() {
        return Vec::new();
    }
    let Some(registry) = registry else {
        return vec!["MCP is not available in this session".into()];
    };
    let off = |name: &str| {
        catalog
            .get(name)
            .is_none()
            .then(|| format!("`{name}` is turned off in this session"))
    };
    let kept = |name: &&String| !role.denied_tools.contains(name);
    let listed: Vec<&String> = role
        .tools
        .iter()
        .flatten()
        .filter(|name| is_query_name(name))
        .collect();
    if !listed.is_empty() {
        return listed
            .into_iter()
            .filter(kept)
            .filter_map(|name| {
                registry
                    .team_query_refusal(name, &role.id)
                    .or_else(|| {
                        let server = registry.team_query_info(name, &role.id)?.server_name;
                        (!servers.contains(&server)).then(|| {
                            format!("`{name}` belongs to MCP server `{server}`, which allowed_mcp_servers does not name")
                        })
                    })
                    .or_else(|| off(name))
            })
            .collect();
    }
    let mut reasons: Vec<String> = servers
        .iter()
        .flat_map(|server| registry.team_query_gaps(server, &role.id))
        .collect();
    reasons.extend(
        registry
            .team_query_aliases(&role.id, servers)
            .iter()
            .filter(kept)
            .filter_map(|name| off(name)),
    );
    reasons
}

/// Grants in the MCP config that a role selecting no server leaves unused.
fn unselected(role: &Role, roles: &[Role], registry: &McpRegistry) -> Vec<String> {
    // A role that lists single MCP tools has selected: those are all it asks for.
    if role.tools.iter().flatten().any(|name| is_query_name(name)) {
        return Vec::new();
    }
    let id = &role.id;
    registry
        .team_grants()
        .into_iter()
        .filter_map(|(server, granted)| {
            if granted == *id {
                return Some(format!(
                    "MCP server `{server}` grants role `{id}` tools, but the role selects no \
                     server; its file `agents/{id}.md` needs `allowed_mcp_servers: [{server}]`, \
                     or `[]` to leave them out"
                ));
            }
            // Any other name may be a role of another project: these grants are
            // the person's and hold everywhere. A permission's name is a mix-up.
            let mixed_up = matches!(granted.as_str(), "explore" | "worker")
                && !roles.iter().any(|role| role.id == granted);
            mixed_up.then(|| {
                format!(
                    "MCP server `{server}` grants tools to `{granted}`, which is a permission and \
                     not a role; teamReadOnlyTools needs the role's name, which is its file's \
                     name, and that file needs `allowed_mcp_servers: [{server}]`"
                )
            })
        })
        .collect()
}

/// A busy lead can resume before claiming a queued note. Its member still
/// logged the authorized tool's result. Never accept a pointer printed by
/// another tool or by the member's own prose.
async fn member_logged_reference(lead: &Agent, member: &str, id: &str) -> bool {
    use crate::session::SessionEvent;
    let Some(store) = lead.ctx().service::<crate::seams::SessionPersistenceSvc>() else {
        return false;
    };
    let Ok(children) = store.children(lead.session_id()).await else {
        return false;
    };
    let Some(child) = children
        .iter()
        .find(|h| h.member.as_ref().is_some_and(|m| m.name == member))
    else {
        return false;
    };
    let Ok(events) = store.load(&child.id).await else {
        return false;
    };
    let marker = format!("Team evidence {id}\n");
    events.iter().enumerate().rev().any(|(index, entry)| {
        let SessionEvent::ToolResultLogged { turn, round, call_id, content, .. } = &entry.event else { return false };
        content.starts_with(&marker) && events[..index].iter().rev().any(|e| matches!(&e.event,
            SessionEvent::ToolStarted {turn: t, round: r, call} if t == turn && r == round && &call.id == call_id && is_query_name(&call.name)))
    })
}

pub(super) async fn read_evidence(
    lead: &Agent,
    member: Option<&str>,
    id: Option<&str>,
) -> Result<String, String> {
    use crate::session::{InjectionOrigin, SessionEvent};
    let member = member
        .filter(|m| !m.is_empty())
        .ok_or("evidence requires the member name")?;
    let id = id.ok_or("evidence requires the query reference")?;
    // The artifact directory is project-local. A file placed there is not
    // proof of a query: the runtime must have issued this reference to this lead.
    let prefix = format!("Team evidence {id} from {member} (");
    if !lead.session().contains_event(|event| {
        matches!(event, SessionEvent::Injected {
        origin: InjectionOrigin::TeamNote { member: sender }, text, ..
    } if sender == member && text.starts_with(&prefix))
    }) && !member_logged_reference(lead, member, id).await
    {
        return Err("The team has no recorded query with that member and reference".into());
    }
    let store = lead
        .ctx()
        .require::<crate::seams::OutputArtifactsSvc>()
        .map_err(|e| e.to_string())?
        .team_evidence(lead.session_id(), member);
    let id = id.to_owned();
    let bytes = tokio::task::spawn_blocking(move || store.get_input(&id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Evidence unavailable for this member: {e}"))?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

pub(super) struct MemberQuery {
    pub lead: std::sync::Weak<Agent>,
    pub name: String,
    pub description: String,
    pub role: String,
    pub allowed_servers: Option<Vec<String>>,
    pub member: String,
    pub registry: Arc<McpRegistry>,
    pub catalog: std::sync::Weak<ToolBox>,
    pub evidence: Arc<ArtifactStore>,
}

impl MemberQuery {
    fn adapter(&self) -> Option<McpToolAdapter> {
        self.catalog.upgrade()?.get(&self.name)?;
        if let Some(servers) = &self.allowed_servers {
            let info = self.registry.team_query_info(&self.name, &self.role)?;
            if !servers.contains(&info.server_name) {
                return None;
            }
        }
        McpToolAdapter::for_team(self.registry.clone(), &self.name, &self.role)
    }
}

#[async_trait]
impl Tool for MemberQuery {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn parameters_schema(&self) -> Value {
        self.adapter()
            .map(|tool| tool.parameters_schema())
            .unwrap_or_else(|| json!({"type":"object"}))
    }
    fn read_only_hint(&self) -> bool {
        true
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let Some(adapter) = self.adapter() else {
            return fail(format!(
                "{} is unavailable or no longer authorized for role {}",
                self.name, self.role
            ));
        };
        let mut result = adapter.execute(args, ctx).await;
        if ctx.cancel.is_cancelled() {
            return result;
        }
        if result.content.len() + args.len() > 4 * 1024 * 1024 {
            return fail("Team query exceeded the 4 MiB evidence limit. Narrow the query.");
        }
        let mut record = json!({
            "member": self.member, "role": self.role, "tool": self.name,
            "call_id": ctx.progress.source_id(), "arguments": serde_json::from_str::<Value>(args).unwrap_or(Value::Null),
            "is_error": result.is_error, "content": result.content
        });
        let store = self.evidence.clone();
        let images = result.images.clone();
        let saved = tokio::task::spawn_blocking(move || {
            // The pictures themselves are in the member's log, with this result.
            // The record names them by the hash of their data there: a second
            // copy would cost disk, and base64 is nothing a lead can read.
            if !images.is_empty() {
                record["images"] = images
                    .iter()
                    .map(|image| {
                        json!({
                            "media_type": image.media_type,
                            "base64_sha256": ArtifactStore::input_id(image.data.as_bytes()),
                        })
                    })
                    .collect();
            }
            store.put_input(record.to_string().as_bytes())
        })
        .await;
        match saved {
            Ok(Ok(id)) => {
                if let Some(lead) = self.lead.upgrade() {
                    lead.note(
                        format!("Team evidence {id} from {} ({})", self.member, self.name),
                        crate::session::InjectionOrigin::TeamNote {
                            member: self.member.clone(),
                        },
                    );
                }
                result.content = format!("Team evidence {id}\n{}", result.content);
            }
            Ok(Err(e)) => {
                return fail(format!(
                    "Team query finished but its evidence could not be saved: {e}"
                ))
            }
            Err(e) => return fail(format!("Team evidence writer failed: {e}")),
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_query_becomes_the_published_one() {
        for (server, tool) in [
            ("自助数据模板查询", "template_info"),
            ("my.docs server", "find"),
            (
                "a-server-with-quite-a-long-name-of-its-own",
                "and_a_long_tool_name_too",
            ),
        ] {
            let name = published_name(&format!("mcp__{server}__{tool}")).unwrap();
            assert_eq!(name.as_deref(), Some(&*mcp_tool_full_name(server, tool)));
            assert!(is_query_name(&name.unwrap()));
        }
    }

    #[test]
    fn a_published_name_and_a_built_in_stay_as_they_are() {
        let hashed = mcp_tool_full_name("自助数据模板查询", "template_info");
        for name in [
            "mcp__docs__find",
            "mcp__docs__a__b",
            &hashed,
            "read_file",
            "mcp__",
            "mcp____x",
        ] {
            assert_eq!(published_name(name), Ok(None), "{name}");
        }
    }

    #[test]
    fn a_server_that_cannot_be_told_from_the_tool_is_an_error() {
        for name in [
            "mcp__数据__中心__find",
            "mcp__数据___find",
            "mcp__数据__find__",
        ] {
            let problem = published_name(name).unwrap_err();
            assert!(problem.contains("allowed_mcp_servers"), "{name}: {problem}");
        }
    }
}
