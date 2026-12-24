//! One stable dispatch service per runtime. Reconnection only happens before a
//! new step, never inside an approved call or while processing its result.
use super::*;
use atomcode_capabilities::{plugin::dsh_trust, ProductDirs};
use atomcode_harness::events::{PreStep, StepDecision, TurnProgress, TurnStopping};
use atomcode_harness::seams::{ToolBox, ToolDispatch, ToolDispatchSvc, ToolPreparation};
use atomcode_kernel::tool::ToolCall;
use tokio::time::Instant;

struct State {
    live: Option<Arc<Runtime>>,
    /// The first start is still running in the background. Which policies are
    /// required is not known yet, so whatever they could govern waits for it.
    first_start: bool,
    retry_at: Instant,
    failures: u32,
    tool_required: bool,
    step_required: bool,
    unreadable_ledger: bool,
    reason: String,
}

pub(super) struct Supervisor {
    pub(super) shadow_epoch: Arc<Mutex<Option<uuid::Uuid>>>,
    pub(super) drive: Option<drive::Drive>,
    pub(super) dirs: Arc<ProductDirs>,
    pub(super) owner: String,
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) reasoning_effort: Option<String>,
    pub(super) commands: std::sync::Weak<atomcode_harness::commands::CommandCatalog>,
    pub(super) catalog: std::sync::Weak<ToolBox>,
    state: Mutex<State>,
    pub(super) stop: tokio_util::sync::CancellationToken,
    prompts: Mutex<Vec<std::sync::Weak<PromptRegistry>>>,
    starting: tokio::sync::Mutex<()>,
}

impl Supervisor {
    pub(super) async fn mount(
        ctx: &Context,
        config: &Value,
        drive: Option<drive::Drive>,
        background: bool,
    ) -> Result<(), String> {
        let host = Arc::new(Self {
            shadow_epoch: Default::default(),
            drive,
            dirs: atomcode_harness::product_dirs(ctx)?,
            owner: ctx.entry(),
            provider: config["provider"]
                .as_str()
                .ok_or("missing DSH provider name")?
                .into(),
            reasoning_effort: config["reasoningEffort"].as_str().map(str::to_owned),
            model: config["model"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or(
                    ctx.require::<LlmSvc>()
                        .map_err(|e| e.to_string())?
                        .model_name()
                        .to_owned(),
                ),
            commands: ctx
                .service::<atomcode_harness::seams::CommandsSvc>()
                .map(|c| Arc::downgrade(&c))
                .unwrap_or_default(),
            catalog: Arc::downgrade(&ctx.require::<ToolsSvc>().map_err(|e| e.to_string())?),
            state: Mutex::new(State {
                live: None,
                first_start: false,
                retry_at: Instant::now(),
                failures: 0,
                tool_required: false,
                step_required: false,
                unreadable_ledger: false,
                reason: String::new(),
            }),
            stop: Default::default(),
            prompts: Default::default(),
            starting: Default::default(),
        });
        // Decided before any listener is registered: nothing may run between
        // here and the start without knowing that it has to wait.
        let background = background && {
            let mut state = host.state.lock().unwrap();
            state.first_start = !host.dormant(&state);
            state.first_start
        };
        if !background {
            host.ensure().await;
        }
        let _ = ctx
            .provide::<ToolDispatchSvc>(host.clone())
            .map_err(|e| e.to_string())?;
        let _ = ctx.on_waterfall::<PreStep>(host.clone(), false);
        let _ = ctx.on_waterfall::<AgentRequest>(host.clone(), false);
        let _ = ctx.on_serial::<TurnStopping>(host.clone());
        let _ = ctx.on_parallel::<TurnFinishing>(host.clone());
        let created = host.clone();
        let _ = ctx
            .on_emit::<atomcode_harness::events::AgentCreated>(move |_| created.schedule_members());
        let removed = host.clone();
        let _ = ctx.on_emit::<atomcode_harness::events::AgentRemoved>(move |gone| {
            if let Some(live) = removed.live() {
                live.remove_agent_commands(&gone.session, gone.id);
            }
            removed.schedule_members();
        });
        if let Some(drive) = host.drive.clone() {
            let statuses = host.clone();
            let _ = ctx.on_emit::<atomcode_harness::events::AgentStatusChanged>(move |change| {
                let member = statuses
                    .live()
                    .and_then(|r| r.members.as_ref()?.get(&change.session));
                if let Some(drive) = member
                    .as_ref()
                    .map(|m| &m.drive)
                    .or_else(|| (change.session == drive.session).then_some(&drive))
                {
                    let mut state = drive.status.lock().unwrap();
                    *state = (
                        state.0 + 1,
                        change.status != atomcode_harness::agent::AgentStatus::Idle,
                    );
                    drive.history_changed.notify_waiters();
                }
            });
        }
        let rewind = host.clone();
        let _ = ctx.on_emit::<atomcode_harness::events::SessionEventCommitted>(move |record| {
            use atomcode_harness::session::SessionEvent;
            let member = rewind.live().and_then(|r|r.members.as_ref()?.get(&record.session));
            let Some(drive) = rewind
                .drive
                .as_ref()
                .filter(|d| d.session == record.session).or_else(|| member.as_ref().map(|m|&m.drive))
            else {
                return;
            };
            if !record.event.is_transient() {
                drive.history_changed.notify_waiters();
            }
            if matches!(&record.event, SessionEvent::Rewound {scope,..} if scope.takes_back_conversation()) {
                let mut epoch = rewind.shadow_epoch.lock().unwrap();
                if epoch.is_some() {
                    // Retire the old writer while the rewind still owns the log.
                    *epoch = Some(uuid::Uuid::new_v4());
                    drop(epoch);
                    {
                        let mut state = rewind.state.lock().unwrap();
                        if let Some(live) = &state.live {
                            live.rpc.disconnect();
                        }
                        state.retry_at = Instant::now();
                    }
                    let restart = rewind.clone();
                    tokio::spawn(async move {
                        restart.ensure().await;
                    });
                }
            }
        });
        // The team row may already have recreated idle members before this
        // optional host mounted. Subscribe first, then inspect the live registry.
        host.schedule_members();
        if background {
            let starting = host.clone();
            tokio::spawn(async move {
                starting.ensure().await;
                starting.schedule_members();
            });
        }
        let diagnostic = host.clone();
        atomcode_harness::plugins::self_knowledge::describes_live(
            ctx,
            atomcode_harness::seams::Aspect::Operations,
            "dsh-host",
            25,
            move |_| {
                let configured = dsh_trust::configured_packages(&diagnostic.dirs);
                let state = diagnostic.state.lock().unwrap();
                if configured.as_ref().is_ok_and(Vec::is_empty)
                    && state.live.is_none()
                    && state.reason.is_empty()
                    && !state.first_start
                {
                    return None;
                }
                let configured = match configured {
                    Ok(names) if names.is_empty() => "No configured DSH packages.".into(),
                    Ok(names) => format!("Configured packages: {}.", names.join(", ")),
                    Err(_) => "Cannot read the configured DSH package list.".into(),
                };
                let status = match &state.live {
                    Some(r) if r.rpc.closed().is_cancelled() => "Sidecar disconnected.".into(),
                    Some(r) => {
                        let packages = r.profile.active_packages();
                        if packages.is_empty() {
                            "No plugin package has active rows in this runtime.".into()
                        } else {
                            format!(
                                "Packages with active rows in this runtime: {}.",
                                packages.join(", ")
                            )
                        }
                    }
                    None if !state.reason.is_empty() => "Sidecar unavailable.".into(),
                    None if state.first_start => "Sidecar is starting.".into(),
                    None => "DSH is dormant in this runtime.".into(),
                };
                Some(format!("DSH plugins: {configured} {status} Use `atomcode plugin list` for installed packages. Install with `atomcode plugin install dsh:<npm-spec>`, then authorize its Node code with `atomcode plugin trust dsh:<package>`. Revoke with `atomcode plugin untrust dsh:<package>`."))
            },
        );
        inventory::register(&host);
        let _ = ctx.effect(move || {
            host.stop.cancel();
            host.shadow_epoch.lock().unwrap().take();
            for registry in host
                .prompts
                .lock()
                .unwrap()
                .iter()
                .filter_map(|p| p.upgrade())
            {
                registry.remove("dsh-host");
            }
            if let Some(runtime) = host.live() {
                runtime.retire_resources();
                runtime.rpc.disconnect();
                runtime.withdraw_catalog();
            }
        });
        Ok(())
    }

    fn schedule_members(&self) {
        if let Some(runtime) = self.live().filter(|r| r.members.is_some()) {
            tokio::spawn(async move {
                runtime.refresh_members().await;
            });
        }
    }

    pub(super) fn stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    pub(super) async fn browser_connection(
        &self,
    ) -> Result<Option<Arc<atomcode_capabilities::dsh::Connection>>, String> {
        let revision = dsh_trust::profile_revision(&self.dirs).map_err(|e| e.to_string())?;
        self.ensure_for_revision(Some(revision)).await;
        Ok(self
            .live()
            .filter(|r| r.revision == revision && !r.rpc.closed().is_cancelled())
            .map(|r| r.rpc.clone()))
    }

    pub(super) fn live(&self) -> Option<Arc<Runtime>> {
        self.state.lock().unwrap().live.clone()
    }

    /// Nothing was ever installed: probe without creating a profile or backing
    /// off the first installation. Any failure since keeps normal recovery.
    fn dormant(&self, state: &State) -> bool {
        state.live.is_none()
            && state.failures == 0
            && matches!(entry(&self.dirs).try_exists(), Ok(false))
            && matches!(dsh_trust::policy_dir(&self.dirs).try_exists(), Ok(false))
    }

    /// Wait for a background first start, and join it if it has not begun.
    async fn settled(&self) {
        let pending = self.state.lock().unwrap().first_start;
        if pending {
            self.ensure().await;
        }
    }

    async fn ensure(&self) {
        self.ensure_for_revision(None).await;
    }

    async fn ensure_for_revision(&self, revision: Option<u64>) {
        let _serial = self.starting.lock().await;
        {
            let mut state = self.state.lock().unwrap();
            if self.dormant(&state) {
                state.first_start = false;
                return;
            }
            // An explicit catalogue read can follow a committed profile change
            // immediately; ordinary transient failures retain their backoff.
            let known = revision.zip(state.live.as_ref());
            if known.is_some_and(|(rev, live)| rev < live.revision) {
                return;
            }
            let changed = known.is_some_and(|(rev, live)| rev > live.revision);
            if let Some(live) = &state.live {
                if !live.rpc.closed().is_cancelled() {
                    // Idle hosts without trusted code hold no live lease. Observe
                    // a newly approved bundle on demand without an idle poller.
                    if !changed
                        && (!live.trusted_digests.is_empty()
                            || dsh_trust::profile_revision(&self.dirs).ok() == Some(live.revision))
                    {
                        return;
                    }
                    live.rpc.disconnect();
                }
            }
            if !changed && Instant::now() < state.retry_at {
                return;
            }
            if let Some(old) = &state.live {
                old.withdraw_catalog();
            }
        }
        let started = std::time::Instant::now();
        let mut seen = SeenPolicies::default();
        let activation = dsh_trust::lock_for_activation(&self.dirs);
        let profile_busy = activation.as_ref().is_err_and(|err| {
            err.downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.raw_os_error() == fs2::lock_contended_error().raw_os_error())
        });
        let result = match activation {
            Ok(lease) => tokio::select! { biased;
                _ = self.stop.cancelled() => return,
                result = start(self, &mut seen, lease) => result,
            },
            Err(error) => Err(error.to_string()),
        };
        crate::runtime::record_startup_phase("dsh_start", started.elapsed(), Some(result.is_ok()));
        let mut state = self.state.lock().unwrap();
        state.first_start = false;
        match result {
            Ok(runtime) => {
                if self.stop.is_cancelled() {
                    runtime.rpc.disconnect();
                    runtime.withdraw_catalog();
                    return;
                }
                // A rewind while this start ran retired its journal, and had no
                // live connection to drop. Drop it here; the next ensure starts
                // one that reads the rewound log.
                let outdated = runtime.journal.as_ref().is_some_and(|j| j.retired());
                if outdated {
                    runtime.rpc.disconnect();
                }
                state.live = Some(runtime);
                state.failures = 0;
                state.retry_at = Instant::now()
                    + if outdated {
                        Duration::ZERO
                    } else {
                        Duration::from_secs(1)
                    };
                state.reason.clear();
            }
            Err(reason) => {
                // While preparing the replacement the previous gate stays installed.
                // Only explicit management removes rows from the durable ledger.
                let required = dsh_trust::required_policies(&self.dirs);
                state.unreadable_ledger = required.is_err();
                state.tool_required = seen.tool
                    || required
                        .as_ref()
                        .map_or(true, |rows| rows.iter().any(|p| p.role != "step"));
                state.step_required = seen.step
                    || required
                        .as_ref()
                        .map_or(true, |rows| rows.iter().any(|p| p.role == "step"));
                let owners = required
                    .into_iter()
                    .flatten()
                    .map(|p| p.package)
                    .collect::<std::collections::BTreeSet<_>>();
                state.reason = if owners.is_empty() {
                    reason
                } else {
                    format!("{reason}; required by {owners:?}. Restore the package or revoke its trust.")
                };
                tracing::warn!(reason = %state.reason, "DSH host unavailable");
                state.live = None;
                if profile_busy {
                    // The profile writer can already be done by the time its UI refresh arrives.
                    state.retry_at = Instant::now();
                } else {
                    state.failures = state.failures.saturating_add(1);
                    state.retry_at =
                        Instant::now() + Duration::from_secs(1 << state.failures.min(5));
                }
            }
        }
    }
}

#[async_trait]
impl ToolDispatch for Supervisor {
    async fn prepare_step(self: Arc<Self>, ctx: &Context) {
        self.ensure().await;
        let live = self.live();
        let contributes = live.as_ref().is_some_and(|r| r.step_contributions);
        if !contributes && self.prompts.lock().unwrap().is_empty() {
            if let Some(live) = live {
                live.refresh_members().await;
            }
            return;
        }
        let prompts = ctx.service::<atomcode_harness::seams::SystemPromptSvc>();
        if let Some(p) = &prompts {
            p.remove("dsh-host");
            let ptr = Arc::downgrade(p);
            let mut owners = self.prompts.lock().unwrap();
            owners.retain(|item| item.strong_count() > 0 && (contributes || !item.ptr_eq(&ptr)));
            if contributes && !owners.iter().any(|item| item.ptr_eq(&ptr)) {
                owners.push(ptr);
            }
        }
        if let Some(live) = live {
            live.refresh_members().await;
            live.refresh_step(prompts.as_deref()).await;
        }
    }
    fn applies(&self, tool: &Arc<dyn Tool>) -> bool {
        let state = self.state.lock().unwrap();
        state
            .live
            .as_ref()
            .map_or(state.tool_required || state.first_start, |r| {
                r.applies(tool)
            })
    }
    async fn prepare(
        &self,
        call: &ToolCall,
        tool: &Arc<dyn Tool>,
    ) -> Result<Option<ToolPreparation>, String> {
        self.settled().await;
        if let Some(live) = self.live() {
            return live.prepare(call, tool).await;
        }
        let state = self.state.lock().unwrap();
        if state.tool_required {
            Err(format!(
                "required DSH tool policy unavailable: {}",
                state.reason
            ))
        } else {
            Ok(None)
        }
    }
    async fn dispatch(
        &self,
        call: &ToolCall,
        ctx: &ToolContext,
        tool: &Arc<dyn Tool>,
        preparation: &ToolPreparation,
        answered: bool,
        body: futures::future::BoxFuture<'_, ToolResult>,
    ) -> ToolResult {
        if let Some(live) = self.live() {
            return live
                .dispatch(call, ctx, tool, preparation, answered, body)
                .await;
        }
        ToolResult {
            call_id: call.id.clone(),
            is_error: true,
            content: "DSH sidecar changed after approval".into(),
            images: vec![],
        }
    }
}
#[async_trait]
impl Waterfall<AgentRequest> for Supervisor {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        self.settled().await;
        if let Some(live) = self.live() {
            return live.handle(req, next).await;
        }
        {
            let state = self.state.lock().unwrap();
            if state.step_required || state.unreadable_ledger {
                return Err(RequestError::message(format!(
                    "required DSH policy unavailable: {}",
                    state.reason
                )));
            }
        }
        next.run(req).await
    }
}
#[async_trait]
impl Listener<TurnFinishing> for Supervisor {
    async fn call(&self, outcome: &TurnOutcome) -> Option<()> {
        if let Some(live) = self.live() {
            live.call(outcome).await;
        }
        None
    }
}

#[async_trait]
impl Waterfall<PreStep> for Supervisor {
    async fn handle(&self, step: &mut StepDecision, next: Next<'_, PreStep>) -> StepDecision {
        let mut decision = next.run(step).await;
        if decision.rejected.is_some() {
            return decision;
        }
        self.ensure().await;
        let Some(live) = self.live() else {
            let state = self.state.lock().unwrap();
            if state.step_required {
                decision.rejected = Some(format!(
                    "Required DSH step policy unavailable: {}",
                    state.reason
                ));
            }
            return decision;
        };
        if let Some(reason) = live.policy_host.missing_step() {
            decision.rejected = Some(reason);
            return decision;
        }
        let generation = live.policy_host.step_generation();
        if !live.step_injector && generation == 0 {
            return decision;
        };
        let result = tokio::select! {
            biased;
            _ = decision.cancel.cancelled() => return decision,
            result = tokio::time::timeout(Duration::from_secs(2),live.inject_step(&decision, &self.model)) => result,
        };
        match result
            .map_err(|_| "DSH pre-step timed out".to_owned())
            .and_then(|reply| reply)
        {
            Ok(context) => {
                decision.appended.extend(context.appended);
                decision.starts_request_series |= context.starts_series;
                if generation != 0 {
                    live.step_admissions.lock().unwrap().insert(
                        decision.session_id.clone(),
                        (decision.turn, decision.step, generation),
                    );
                }
            }
            Err(reason) if live.policy_host.step_generation() != 0 => {
                decision.rejected = Some(reason)
            }
            Err(error) => {
                if live.step_warning.set(()).is_ok() {
                    tracing::warn!(%error, "Skipped DSH pre-step context");
                }
            }
        }
        decision
    }
}

#[async_trait]
impl Listener<TurnStopping> for Supervisor {
    async fn call(&self, progress: &TurnProgress) -> Option<atomcode_kernel::event::StopReason> {
        use atomcode_kernel::event::StopReason;
        if progress.continuing {
            return None;
        }
        let live = self.live().filter(|live| live.turn_stopping)?;
        let session = session()?;
        let agent = live
            .drive
            .as_ref()?
            .agents
            .upgrade()?
            .by_session(&session)?;
        let stop = agent.cancel_token();
        // A driver cancel closes the lead's pending approval before the kernel
        // receives Cancel. Both signals must outrank the resulting refusal.
        let driver_stop = if agent.parent().is_none() {
            live.drive.as_ref()?.runtime_stop()?
        } else {
            stop.clone()
        };
        let mut boundary = live.stopping.open(&session, &stop);
        let params = json!({"session":session,"turn":progress.turn,"boundary":boundary.id});
        let response = tokio::select! {
            biased;
            _ = stop.cancelled() => return Some(StopReason::Cancelled),
            _ = driver_stop.cancelled() => return Some(StopReason::Cancelled),
            result = tokio::time::timeout(Duration::from_secs(2),live.rpc.request("agent/turnStopping",params)) => result.ok()?.ok()?,
        };
        if let Err(reason) = live.verify_facts(&response) {
            tracing::warn!(%reason,"Unconfirmed DSH turn-stopping facts");
            return Some(StopReason::InternalError);
        }
        if let Some(reason) = response["listenerError"].as_str() {
            tracing::warn!(%reason, "DSH turn-stopping listener failed");
            return Some(StopReason::InternalError);
        }
        let count = response["steers"].as_u64().unwrap_or(0);
        let disconnected = live.rpc.closed();
        tokio::select! {
            biased;
            _ = stop.cancelled() => return Some(StopReason::Cancelled),
            _ = driver_stop.cancelled() => return Some(StopReason::Cancelled),
            _ = disconnected.cancelled() => (),
            result = boundary.wait(count) => if result.is_err() { return Some(StopReason::InternalError); },
        }
        None
    }
}
