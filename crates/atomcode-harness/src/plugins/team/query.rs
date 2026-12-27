//! A role selects a published MCP query. The connected server's user/driver
//! configuration authorizes it, including after a reconnect or session restore.
use super::{fail, Agent, Arc, Role, Tool, ToolBox, ToolContext, ToolResult, Value};
use async_trait::async_trait;
use atomcode_capabilities::mcp::{McpRegistry, McpToolAdapter};
use atomcode_capabilities::tools::ArtifactStore;
use serde_json::json;

pub(super) fn is_query_name(name: &str) -> bool {
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .is_some_and(|(server, tool)| !server.is_empty() && !tool.is_empty())
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// The MCP tools `role`'s file asks for that its member will not get, each with
/// the reason. `allowed_mcp_servers` alone grants nothing — the user-level MCP
/// config does — so without this a member simply had no tools and nobody was
/// told why. An empty server list asks for none, and is not reported.
pub(super) fn withheld(
    role: &Role,
    registry: Option<&McpRegistry>,
    catalog: &ToolBox,
) -> Vec<String> {
    let Some(servers) = role.allowed_mcp_servers.as_ref().filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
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
