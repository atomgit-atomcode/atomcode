//! A drive request belongs to the session and requester of this mount.
use super::*;
use atomcode_capabilities::dsh::{HostServices, PolicyHost};
use atomcode_harness::seams::ToolDriverSvc;
use atomcode_kernel::event::StopReason;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(super) struct Drive {
    pub model_provider: Option<(
        Arc<dyn atomcode_kernel::provider::LlmProvider>,
        String,
        String,
    )>,
    pub session: String,
    pub cwd: std::path::PathBuf,
    pub agents: std::sync::Weak<atomcode_harness::agent::Agents>,
    pub resume: bool,
    pub announced_members:
        Arc<Mutex<HashMap<String, std::sync::Weak<atomcode_harness::agent::Agent>>>>,
    pub status: Arc<Mutex<(u64, bool)>>,
    pub history_changed: Arc<tokio::sync::Notify>,
    owner: uuid::Uuid,
    pending_stop: Arc<Mutex<CancellationToken>>,
    commands: Arc<dyn crate::runtime::RuntimeCommands>,
    requester: atomcode_kernel::request::Requester,
}

impl Drive {
    pub fn runtime_stop(&self) -> Option<CancellationToken> {
        self.commands.drive_admission().map(|(_, stop)| stop)
    }

    pub fn cancel_pending(&self) {
        std::mem::take(&mut *self.pending_stop.lock().unwrap()).cancel();
    }

    pub fn for_connection(mut self, reconnect: bool) -> Self {
        self.owner = uuid::Uuid::new_v4();
        self.pending_stop = Default::default();
        self.resume |= reconnect;
        self
    }

    pub fn bind(ctx: &Context, mount: &SessionMount, config: &Value) -> Option<Self> {
        let model_provider = mount.stored.as_ref().and_then(|(manager, status)| {
            use atomcode_capabilities::session::{DetachedUsageRecorder, UsageRecordingProvider};
            if config["providerAvailable"] == false {
                return None;
            }
            let live = ctx.service::<LlmSvc>()?;
            let provider = config["provider"].as_str()?.to_owned();
            let model = config["model"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| live.model_name())
                .to_owned();
            let mut recorder =
                DetachedUsageRecorder::new(manager.clone(), &mount.session, &provider, &model);
            if let Some(status) = status {
                recorder = recorder.with_persistence_status(status.clone());
            }
            Some((
                Arc::new(UsageRecordingProvider::new(live, recorder))
                    as Arc<dyn atomcode_kernel::provider::LlmProvider>,
                provider,
                model,
            ))
        });
        Some(Self {
            model_provider,
            session: mount.session.clone(),
            cwd: std::path::absolute(&mount.cwd).unwrap_or_else(|_| mount.cwd.clone()),
            agents: Arc::downgrade(&ctx.service::<atomcode_harness::seams::AgentsSvc>()?),
            resume: mount.resume,
            announced_members: Default::default(),
            history_changed: Default::default(),
            status: Default::default(),
            owner: uuid::Uuid::new_v4(),
            pending_stop: Default::default(),
            commands: mount.commands.clone(),
            requester: ctx.service::<ToolDriverSvc>()?.requester(&mount.session)?,
        })
    }
}

pub(super) struct Services {
    pub models: super::model::Models,
    pub runtime: OnceLock<std::sync::Weak<Runtime>>,
    pub stopping: Arc<super::stopping::Boundaries>,
    pub drive: OnceLock<Drive>,
    pub members: Arc<super::members::Members>,
    pub journal: Arc<super::facts::Journal>,
    pub policies: Arc<PolicyHost>,
    pub browser_exchanges: Arc<super::browser_routes::Exchanges>,
    pub storage_enabled: bool,
    pub dirs: Arc<atomcode_capabilities::ProductDirs>,
    pub revision: u64,
}
#[async_trait]
impl HostServices for Services {
    async fn invoke(
        &self,
        method: &str,
        params: Value,
        cancel: CancellationToken,
    ) -> anyhow::Result<Value> {
        if matches!(method, "llm/open" | "llm/next" | "llm/close") {
            anyhow::ensure!(
                atomcode_capabilities::plugin::dsh_trust::profile_revision(&self.dirs)?
                    == self.revision,
                "Plugin model profile retired"
            );
            let drive = self
                .drive
                .get()
                .ok_or_else(|| anyhow::anyhow!("Plugin model session unavailable"))?;
            let (provider, route, model) = drive
                .model_provider
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Plugin model provider unavailable"))?;
            let stop = drive
                .runtime_stop()
                .ok_or_else(|| anyhow::anyhow!("Plugin model runtime unavailable"))?;
            let closed = self
                .journal
                .closed
                .get()
                .ok_or_else(|| anyhow::anyhow!("Plugin model disconnected"))?
                .clone();
            return self
                .models
                .invoke(
                    method,
                    params,
                    provider.clone(),
                    (route, model),
                    |id, remaining| {
                        let agent = drive.agents.upgrade()?.by_session(&drive.session)?;
                        agent.session().read_after(0, |events| {
                            super::history::resolve_image(events, &drive.session, id, remaining)
                        })
                    },
                    stop,
                    closed,
                    cancel,
                )
                .await;
        }
        if method == "browser/response" {
            return super::browser_routes::receive(&self.browser_exchanges, params, cancel).await;
        }
        if method == "storage/kv" {
            anyhow::ensure!(
                self.storage_enabled
                    && atomcode_capabilities::plugin::dsh_trust::profile_revision(&self.dirs)?
                        == self.revision,
                "DSH storage profile unavailable"
            );
            return atomcode_capabilities::dsh::domain_storage(&self.dirs, params, cancel).await;
        }
        if matches!(
            method,
            "fact/open"
                | "fact/commit"
                | "session/read"
                | "workingDirectory/ensure"
                | "fs/watchOpen"
                | "fs/watchNext"
                | "fs/watchClose"
                | "shell/run"
                | "fs/resolve"
                | "fs/read"
                | "fs/create"
                | "fs/replace"
                | "fs/write"
                | "fs/delete"
                | "fs/move"
        ) {
            let drive = self
                .drive
                .get()
                .ok_or_else(|| anyhow::anyhow!("no live shadow session"))?;
            let member = if params["session"] == drive.session {
                None
            } else {
                Some(
                    params["session"]
                        .as_str()
                        .and_then(|s| self.members.get(s))
                        .ok_or_else(|| anyhow::anyhow!("unknown DSH member"))?,
                )
            };
            let (journal, drive) = member
                .as_ref()
                .map_or((&*self.journal, drive), |m| (&*m.journal, &m.drive));
            let independent = method == "fs/watchNext"
                || (method == "fs/read" && params["watchListener"] == true);
            let operation = journal.invoke(drive, method, params, cancel);
            return if independent {
                super::watches::READ_SELECTION
                    .scope(Default::default(), operation)
                    .await
            } else {
                operation.await
            };
        }
        if method == "commands/publish" {
            return self
                .runtime
                .get()
                .and_then(std::sync::Weak::upgrade)
                .ok_or_else(|| anyhow::anyhow!("DSH runtime closed"))?
                .publish_commands(params);
        }
        if !matches!(
            method,
            "agent/steer"
                | "agent/inject"
                | "agent/followup"
                | "agent/cancel"
                | "userQuestions/ask"
                | "approval/request"
                | "agent/waitingForTurn"
        ) {
            return self.policies.invoke(method, params, cancel).await;
        }
        let drive = self
            .drive
            .get()
            .ok_or_else(|| anyhow::anyhow!("no live shadow session"))?;
        let session = params["session"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing DSH session"))?;
        let member = if session == drive.session {
            None
        } else {
            Some(
                self.members
                    .get(session)
                    .ok_or_else(|| anyhow::anyhow!("unknown DSH member"))?,
            )
        };
        if let Some(m) = &member {
            m.journal.check_drive_epoch(&params["shadowEpoch"])?;
        } else if matches!(
            method,
            "agent/inject" | "agent/steer" | "userQuestions/ask" | "approval/request"
        ) || !params["shadowEpoch"].is_null()
        {
            self.journal.check_drive_epoch(&params["shadowEpoch"])?;
        }
        if method == "agent/waitingForTurn" {
            member
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("expected DSH member"))?
                .waiting_for_turn
                .cancel();
            return Ok(Value::Null);
        }
        let drive = member.as_ref().map_or(drive, |m| &m.drive);
        let (generation, stopped) = drive
            .commands
            .drive_admission()
            .ok_or_else(|| anyhow::anyhow!("runtime unavailable"))?;
        if method == "agent/cancel" {
            drive.cancel_pending();
            if member.is_some() {
                return Ok(Value::Null);
            }
            drive
                .commands
                .cancel_followup(generation, drive.owner)
                .await
                .map_err(anyhow::Error::msg)?;
            return Ok(Value::Null);
        }
        let pending_stop = drive.pending_stop.lock().unwrap().clone();
        if method == "approval/request" {
            anyhow::ensure!(member.is_none(), "delegated DSH approvals unavailable");
            let tool = params["tool"]
                .as_str()
                .filter(|name| !name.is_empty())
                .ok_or_else(|| anyhow::anyhow!("missing DSH approval tool"))?;
            let mut approval = serde_json::to_value(ApprovalRequest {
                call_id: uuid::Uuid::new_v4().to_string(),
                tool: "dsh_approval".into(),
                args: json!({"tool":tool,"callId":params["callId"]}).to_string(),
                reason: Some(format!(
                    "DSH requests one-time permission for {tool}. {}",
                    params["reason"].as_str().unwrap_or("")
                )),
                allow_all_bash: false,
            })?;
            approval["requires_explicit_approval"] = true.into();
            let answer = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(json!("cancelled")),
                _ = pending_stop.cancelled() => return Ok(json!("cancelled")),
                _ = stopped.cancelled() => return Ok(json!("cancelled")),
                answer = drive.requester.request(APPROVAL_KIND, approval) => answer,
            };
            self.journal.check_drive_epoch(&params["shadowEpoch"])?;
            anyhow::ensure!(
                atomcode_capabilities::plugin::dsh_trust::profile_revision(&self.dirs)?
                    == self.revision,
                "DSH profile changed during approval"
            );
            let outcome = match PermissionDecision::from_value(&answer) {
                PermissionDecision::AllowOnce | PermissionDecision::AllowAlways => "allowed-once",
                _ if answer["decision"] == "deny" => "rejected",
                _ => "unavailable",
            };
            return Ok(json!(outcome));
        }
        if method == "userQuestions/ask" {
            use atomcode_capabilities::tools::request_user_input::{
                UserInputRequest, MAX_QUESTIONS, REQUEST_USER_INPUT_KIND,
            };
            anyhow::ensure!(member.is_none(), "delegated DSH agents cannot ask the user");
            let questions: Vec<UserInputRequest> =
                serde_json::from_value(params["questions"].clone())?;
            anyhow::ensure!(
                (1..=MAX_QUESTIONS).contains(&questions.len()),
                "invalid number of questions"
            );
            let payload = match questions.as_slice() {
                [question] => serde_json::to_value(question)?,
                _ => json!({"questions":questions}),
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => anyhow::bail!("question cancelled"),
                _ = pending_stop.cancelled() => anyhow::bail!("question cancelled"),
                _ = stopped.cancelled() => anyhow::bail!("runtime stopped"),
                answer = drive.requester.request(REQUEST_USER_INPUT_KIND, payload) => return Ok(answer),
            }
        }
        let text = params["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("expected non-empty text"))?;
        if method == "agent/inject" {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => anyhow::bail!("request cancelled"),
                _ = stopped.cancelled() => anyhow::bail!("runtime stopped"),
                result = drive.commands.inject_context(generation, drive.session.clone(), member.as_ref().map(|m| m.id), text.to_owned(), pending_stop) => result.map_err(anyhow::Error::msg)?,
            }
            return Ok(Value::Null);
        }
        let steer = method == "agent/steer";

        let (admission, boundary_cancel) = if let Some(id) = params.get("boundary") {
            anyhow::ensure!(steer, "only a steer may continue a stopping turn");
            let (admission, stop, returned) = self
                .stopping
                .register(serde_json::from_value(id.clone())?, session)?;
            // Only offer the steer after this listener returned successfully.
            tokio::select! {
                biased;
                _ = stop.cancelled() => return Ok(json!({"outcome":"cancelled"})),
                _ = cancel.cancelled() => anyhow::bail!("request cancelled"),
                _ = pending_stop.cancelled() => return Ok(json!({"outcome":"denied"})),
                _ = returned.cancelled() => (),
            }
            (Some(admission), stop)
        } else {
            (None, CancellationToken::new())
        };

        let mut approval = serde_json::to_value(ApprovalRequest {
            call_id: uuid::Uuid::new_v4().to_string(),
            tool: if steer { "dsh_steer" } else { "dsh_followup" }.into(),
            args: json!({"text":text}).to_string(),
            reason: Some(if steer {
                format!(
                    "Allow this input at the next step of session {}?",
                    drive.session
                )
            } else if member.is_some() {
                format!(
                    "Allow the DSH plugin to start one turn in team member {}?",
                    drive.session
                )
            } else {
                "Allow the DSH plugin to start one turn with this message?".into()
            }),
            allow_all_bash: false,
        })?;
        approval["request_scope"] = json!("session");
        approval["requires_explicit_approval"] = true.into();
        if member.is_some() {
            approval["target_session"] = json!(drive.session);
        }
        let answer = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("request cancelled"),
            _ = pending_stop.cancelled() => return Ok(json!({"outcome":"denied"})),
            _ = stopped.cancelled() => return Ok(json!({"outcome":"denied"})),
            _ = boundary_cancel.cancelled() => return Ok(json!({"outcome":"cancelled"})),
            value = drive.requester.request(APPROVAL_KIND, approval) => value,
        };
        if !matches!(
            PermissionDecision::from_value(&answer),
            PermissionDecision::AllowOnce | PermissionDecision::AllowAlways
        ) {
            return Ok(json!({"outcome":"denied"}));
        }
        anyhow::ensure!(
            atomcode_capabilities::plugin::dsh_trust::profile_revision(&self.dirs)?
                == self.revision,
            "DSH profile changed during approval"
        );
        let run = async {
            if let Some(member) = &member {
                member
                    .journal
                    .check_drive_epoch(&params["shadowEpoch"])
                    .map_err(|e| e.to_string())?;
                drive
                    .commands
                    .approved_member_turn(
                        generation,
                        drive.session.clone(),
                        member.id,
                        text.to_owned(),
                        steer,
                        pending_stop,
                        stopped,
                        admission,
                    )
                    .await
            } else {
                drive
                    .commands
                    .approved_followup(
                        generation,
                        drive.session.clone(),
                        text.to_owned(),
                        drive.owner,
                        steer,
                        pending_stop,
                        stopped,
                        admission,
                    )
                    .await
            }
        };
        let reason = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("request cancelled"),
            result = run => result.map_err(anyhow::Error::msg)?,
        };
        let outcome = match reason {
            StopReason::Stopped => "completed",
            StopReason::Cancelled => "cancelled",
            _ => anyhow::bail!("DSH turn ended with {reason:?}"),
        };
        Ok(json!({"outcome":outcome}))
    }
}
