//! Per-agent command snapshots published by this sidecar generation.
use super::{json, Runtime, Value};
use async_trait::async_trait;
use atomcode_harness::{
    agent::{Agent, AgentId},
    commands::{CatalogCommand, ExternalCommandExecution, ExternalCommandMetadata, ScopedCommands},
};
use atomcode_kernel::agent::{CommandDescription, CommandTarget};
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};

pub(super) type Views = Mutex<HashMap<String, View>>;
pub(super) struct View {
    agent: AgentId,
    revision: u64,
    commands: Vec<Arc<dyn CatalogCommand>>,
}

#[derive(Deserialize)]
struct Descriptor {
    #[serde(rename = "definitionId")]
    definition_id: Option<String>,
    name: String,
    description: String,
    instance: u64,
    input: Option<Input>,
}
#[derive(Deserialize)]
struct Input {
    attachments: Option<bool>,
    hint: String,
}

struct Command {
    runtime: Weak<Runtime>,
    description: CommandDescription,
    metadata: ExternalCommandMetadata,
    instance: u64,
    agent: AgentId,
}

impl Runtime {
    pub(super) fn command_owner(
        &self,
        session: &str,
    ) -> anyhow::Result<(Arc<Agent>, Arc<super::facts::Journal>)> {
        let drive = self
            .drive
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("DSH drive unavailable"))?;
        let agent = drive
            .agents
            .upgrade()
            .and_then(|agents| agents.by_session(session))
            .ok_or_else(|| anyhow::anyhow!("DSH command agent unavailable"))?;
        let journal = if session == drive.session {
            self.journal.clone()
        } else {
            self.members
                .as_ref()
                .and_then(|members| members.get(session))
                .filter(|m| m.id == agent.id())
                .map(|m| m.journal)
        };
        Ok((
            agent,
            journal.ok_or_else(|| anyhow::anyhow!("DSH command session retired"))?,
        ))
    }

    pub(super) fn publish_commands(self: &Arc<Self>, params: Value) -> anyhow::Result<Value> {
        let session = params["session"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing command session"))?;
        let (agent, journal) = self.command_owner(session)?;
        journal.check_drive_epoch(&params["shadowEpoch"])?;
        let revision = params["revision"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("missing command revision"))?;
        let descriptors: Vec<Descriptor> = serde_json::from_value(params["commands"].clone())?;
        let mut views = self.command_views.lock().unwrap();
        if views
            .get(session)
            .is_some_and(|v| v.agent == agent.id() && v.revision >= revision)
        {
            return Ok(Value::Null);
        }
        let commands = descriptors
            .into_iter()
            .map(|d| {
                Arc::new(Command {
                    agent: agent.id(),
                    instance: d.instance,
                    runtime: Arc::downgrade(self),
                    metadata: ExternalCommandMetadata {
                        definition_id: d.definition_id,
                        accepts_attachments: d.input.as_ref().and_then(|input| input.attachments),
                    },
                    description: CommandDescription {
                        name: d.name,
                        summary: d.description,
                        usage: d.input.map(|i| i.hint),
                        target: CommandTarget::Agent,
                        ..Default::default()
                    },
                }) as Arc<dyn CatalogCommand>
            })
            .collect();
        views.insert(
            session.into(),
            View {
                agent: agent.id(),
                revision,
                commands,
            },
        );
        self.notify_browser_commands(session);
        drop(views);
        notify(&agent);
        Ok(Value::Null)
    }

    pub(super) fn remove_agent_commands(&self, session: &str, id: AgentId) {
        let mut views = self.command_views.lock().unwrap();
        if views.get(session).is_some_and(|view| view.agent == id) {
            views.remove(session);
            self.notify_browser_commands(session);
        }
    }

    fn notify_browser_commands(&self, session: &str) {
        if self
            .drive
            .as_ref()
            .is_some_and(|drive| drive.session == session)
        {
            self.browser_command_revision.send_modify(|rev| *rev += 1);
        }
    }

    pub(super) fn withdraw_commands(&self) {
        let views = std::mem::take(&mut *self.command_views.lock().unwrap());
        for (session, view) in views {
            self.notify_browser_commands(&session);
            if let Ok((agent, _)) = self.command_owner(&session) {
                if agent.id() == view.agent {
                    notify(&agent);
                }
            }
        }
    }
}

fn notify(agent: &Agent) {
    agent
        .ctx()
        .emit::<atomcode_harness::events::AgentCommandsChanged>(
            &atomcode_harness::events::AgentInfo { id: agent.id() },
        );
}

impl ScopedCommands for Runtime {
    fn commands_for(&self, agent: &Agent) -> Vec<Arc<dyn CatalogCommand>> {
        if self.rpc.closed().is_cancelled() {
            return vec![];
        }
        self.command_views
            .lock()
            .unwrap()
            .get(agent.session_id())
            .filter(|v| v.agent == agent.id())
            .map(|v| v.commands.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl CatalogCommand for Command {
    fn describe(&self) -> CommandDescription {
        self.description.clone()
    }
    fn external_metadata(&self) -> ExternalCommandMetadata {
        self.metadata.clone()
    }
    fn external_instance(&self) -> Option<String> {
        Some(format!(
            "{}:{}:{}",
            self.runtime.upgrade()?.epoch,
            self.agent,
            self.instance
        ))
    }
    async fn run(&self, agent: Arc<Agent>, args: &str) -> Result<String, String> {
        self.run_external(agent, args, &[]).await?.into_text()
    }
    async fn run_external(
        &self,
        agent: Arc<Agent>,
        args: &str,
        attachments: &[crate::CommandAttachment],
    ) -> Result<ExternalCommandExecution, String> {
        let runtime = self.runtime.upgrade().ok_or("DSH runtime closed")?;
        let session = agent.session_id();
        let (current, journal) = runtime.command_owner(session).map_err(|e| e.to_string())?;
        if current.id() != self.agent || agent.id() != self.agent {
            return Err("DSH command agent changed".into());
        }
        let mut line = format!("/{}", self.description.name);
        if !args.is_empty() {
            if !args.starts_with(char::is_whitespace) {
                line.push(' ');
            }
            line.push_str(args);
        }
        let stop = runtime
            .drive
            .as_ref()
            .and_then(|drive| drive.runtime_stop())
            .ok_or("DSH runtime closed")?;
        let params = json!({"session":session,"line":line,"instance":self.instance,"attachments":attachments});
        let response = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err("DSH command cancelled".into()),
            reply = runtime.rpc.request("commands/execute",params) => reply.map_err(|e|e.to_string())?,
        };
        journal.verify_result(&response)?;
        if let Some(e) = response["error"].as_str() {
            return Err(e.into());
        }
        if response["execution"].is_null() {
            return Err("DSH command unavailable".into());
        }
        serde_json::from_value(response["execution"].clone())
            .map_err(|error| format!("Invalid DSH command receipt: {error}"))
    }
}
