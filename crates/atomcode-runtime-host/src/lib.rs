//! Host control for the coding runtime: the adapter behind [`HostControl`].
//!
//! `docs/adr/0021` §5 calls this "the host-side adapter that translates the two
//! contracts onto `CodingRuntimeHandle`", and §2.4 of
//! `docs/architecture-target.md` puts a host's own wiring in the Host layer —
//! which today is this binary. It lived in `atomcode-coding` until 2026-09-18,
//! and that is what made a Product crate depend on a front-end contract: the
//! wrong direction, and `atomcode-coding` is in the `legacy/` group that only
//! shrinks.
//!
//! Nothing here is reachable from a front end. A front end sees
//! [`atomcode_host_api::HostConnection`] and never learns whose runtime is
//! behind it.

use atomcode_i18n::screen::{t as tr, t_verbatim as tr_verbatim, Msg as SMsg};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use atomcode_capabilities::session::{CatalogEntry, CatalogScan, SessionManager};
use atomcode_capabilities::tools::bash::{
    drop_job, job_detail, list_jobs, DropOutcome, JobInfo, JobState,
};
use atomcode_harness::feed::Feed;
use atomcode_host_api::{
    BackgroundJob, BackgroundJobState, HostCommand, HostConnection, HostControl, HostError,
    HostEvent, HostReply, StoredSession,
};
use atomcode_kernel::event::{AgentCommand, AgentEvent, CommandError, CommandId};
use tokio::sync::mpsc;

use atomcode_coding::front_end::FrontEnd;
use atomcode_coding::runtime::{
    CodingRuntime, CodingRuntimeEvent, CodingRuntimeHandle, CompactionCompletion,
    ProviderUnavailableReason, RuntimeError, SequencedRuntimeEvent, TurnCompletion, UserInput,
};
use atomcode_coding::{CodingAgentConfig, SideAnswer};

/// What the adapter needs from the process it runs in, beyond the runtime.
///
/// The adapter used to call back into the CLI binary directly, which meant the
/// daemon could not embed it (a crate cycle). Each method here is one of those
/// callbacks: a host installs an implementation once at startup and the adapter
/// asks it, so the same adapter serves a terminal and a daemon.
#[async_trait]
pub trait HostServices: Send + Sync {
    /// Hand the live runtime to whatever publishes it to sharing (`/webui` /
    /// `/sync` / `/app`), which decides for itself whether it is sharing.
    fn remember_live(&self, control: Arc<dyn Live>);
    /// One sequenced event of the foreground runtime, for the sharing layers.
    fn publish_live(&self, runtime_id: usize, event: &SequencedRuntimeEvent);
    /// The person's input, echoed to sharing only when input was accepted.
    fn echo_local_input(&self, input: &UserInput);
    /// Stop every sharing channel; whether any was running.
    fn stop_all_sharing(&self) -> bool;
    /// Apply a language setting to the process (its tables follow on next draw).
    fn apply_language(&self, value: &str);
    /// A browser setup/diagnostic action, answered with the note to show. The
    /// runtime's product directories are passed in: which installation to act on
    /// is the runtime's configuration, not this process's.
    async fn browser(
        &self,
        dirs: &atomcode_capabilities::ProductDirs,
        action: atomcode_host_api::BrowserAction,
    ) -> Result<String, HostError>;
    /// Prepare a catalog session for this runtime to take over, forking when
    /// another live runtime holds it.
    fn prepare_catalog_resume(
        &self,
        project_bucket: &str,
        id: &str,
    ) -> Result<Option<PreparedResume>, String>;
}

/// A catalog session prepared for this runtime, as the adapter needs it: the id
/// to resume, whether it is a copy, and the lease it was prepared under.
pub struct PreparedResume {
    /// The session to hand to the runtime: the one asked for, or its fork.
    pub session_id: String,
    /// Set to the original id when the asked-for session was busy and a copy
    /// was opened instead.
    pub forked_from: Option<String>,
    /// The prepared lease, handed straight to the runtime so there is no
    /// acquire/drop race between deciding and switching.
    pub lease: atomcode_capabilities::session::SessionLease,
}

/// What the sharing layers need from a live runtime, without naming the runtime
/// type. Defined here, with the adapter that implements it, so both a terminal
/// host and a daemon host can speak it.
pub trait Live: Send + Sync {
    fn runtime_id(&self) -> usize;
    fn provider_info(&self) -> Result<(String, String), String>;
    fn handle(&self) -> CodingRuntimeHandle;
    fn session(&self) -> String;
    fn working_dir(&self) -> std::path::PathBuf;
}

/// The exact config revisions on either side of a host-owned settings write.
#[derive(Debug)]
pub struct ConfigFingerprintChange {
    pub before: String,
    pub after: String,
}

/// What a host knows about configuration that a front end asks it to act on:
/// the provider settings a model id means, and the settings as they are now
/// (`docs/adr/0021`, M5.4 addendum). The front end names the intent; the host
/// reads its own configuration.

pub trait HostConfig: Send + Sync {
    /// The agent configuration for `model`, as the host's configuration
    /// resolves that id now.
    fn for_model(&self, model: &str) -> Result<CodingAgentConfig, String>;
    /// The agent configuration as configured now, including launch overrides.
    fn current(&self) -> Result<CodingAgentConfig, String>;

    /// Interactive login adopts the persisted selection, rather than a model
    /// override supplied when the process started.
    fn after_sign_in(&self) -> Result<CodingAgentConfig, String> {
        self.current()
    }

    /// What the configuration *is* right now, as a value that changes when it
    /// changes — a hash of the file, a modification time, a revision.
    ///
    /// A reload asks this before it does anything: with the configuration where
    /// it was, a reload is a re-read of what is on disk beside it (skills), and
    /// the session keeps running in the tree it is already in
    /// (`docs/adr/0022` §2). With the configuration changed, the whole graph is
    /// built again from it — permission rules, hooks and tools are all decided
    /// by it, and patching them one at a time is not a thing this host claims.
    ///
    /// `None` is "cannot tell", and a reload then rebuilds: a host that cannot
    /// say whether its configuration moved should not have a session assume it
    /// did not.
    fn fingerprint(&self) -> Option<String> {
        None
    }

    /// The settings a person may change, with what each is set to now
    /// (`docs/plans/2026-09-18-tui-panels-and-commands-inventory.md` A3).
    ///
    /// The host's file, not the running graph: a screen that patched rows could
    /// turn approval off under a running turn, which is what 0022 §7 removed.
    /// Empty for a host that keeps no such file.
    fn settings(&self) -> Vec<atomcode_host_api::Setting> {
        Vec::new()
    }

    /// Set one, by the id [`Self::settings`] gave it. `Err` says why not — an
    /// id nobody offers, or a value the setting does not accept.
    fn set_setting(&self, id: &str, value: &str) -> Result<(), String> {
        let _ = (id, value);
        Err(tr(SMsg::HostConfigNotEditable).into_owned())
    }

    /// Put one back to what this build does when nobody has said.
    ///
    /// Removing the key, not writing today's default into it: a setting that
    /// was reset follows the build from then on, and one written with the
    /// default's current value stops following. Only the first is what a person
    /// asking for "default" means.
    fn reset_setting(&self, id: &str) -> Result<(), String> {
        let _ = id;
        Err(tr(SMsg::HostConfigNotEditable).into_owned())
    }

    /// The providers this host is configured with, for a person to pick between.
    ///
    /// Never a credential: see [`atomcode_host_api::ProviderChoice`]. Empty
    /// for a host that has no configuration file to read them from.
    fn providers(&self) -> Vec<atomcode_host_api::ProviderChoice> {
        Vec::new()
    }

    /// Make `model` the persisted default, so a `/model <id>` switch survives
    /// the next start instead of being a runtime-only pin.
    ///
    /// The default is a no-op: a host with no file to write keeps the switch
    /// live-only, which is the outcome those hosts already had. A host that
    /// does keep a file overrides this to write the selection (`ConfigFile`).
    fn set_default_model(&self, model: &str) -> Result<(), String> {
        let _ = model;
        Ok(())
    }

    /// Persist a model's reasoning preference after its live change succeeds.
    /// Hosts without a configuration source keep these session-local.
    fn set_reasoning_effort(
        &self,
        selection: &str,
        effort: Option<atomcode_kernel::provider::ReasoningEffort>,
    ) -> Result<Option<ConfigFingerprintChange>, String> {
        let _ = (selection, effort);
        Ok(None)
    }

    fn set_thinking_enabled(
        &self,
        selection: &str,
        on: bool,
    ) -> Result<Option<ConfigFingerprintChange>, String> {
        let _ = (selection, on);
        Ok(None)
    }

    /// Who is signed in, when anybody is.
    ///
    /// `None` is the ordinary answer for a host that runs on a key in a file:
    /// nobody signed in, nothing wrong. What comes back is what a person would
    /// put on a name badge — never a token, never a key, not even truncated
    /// (`docs/adr/0021`; a credential does not belong in an answer a screen
    /// prints and a log keeps).
    fn identity(&self) -> Option<Identity> {
        None
    }

    /// 完成通知和铃声的开关,按现在的配置。
    ///
    /// 每次问,不是启动时抓一份:两个开关的应用时机是 `NextTurn`,
    /// 而“下一回合”正是发通知的那一刻。默认是关着的 —— 一个说不出
    /// 自己配置的宿主不该替人决定要不要弹窗。
    fn notifications(&self) -> atomcode_config::config::NotificationConfig {
        atomcode_config::config::NotificationConfig::default()
    }

    /// 选择 id → 账号名。空表 = 这个宿主说不上来,调用方退回用 id。
    fn accounts(&self) -> std::collections::HashMap<String, String> {
        Default::default()
    }
}

/// Who is signed in, for [`HostConfig::identity`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The name to show. A username, an email, whatever the host signs in with.
    pub who: String,
    /// Anything worth showing beside it — an email, an organisation.
    pub detail: Option<String>,
    /// Where the credential that says so is kept. A path, never its contents.
    pub stored_at: Option<String>,
}

/// Connect a front end to a runtime started with `front_end` in its prepare
/// options.
///
/// Takes the runtime whole: its event stream has one reader, and from here on
/// that reader is this connection. It projects runtime turn numbers for
/// callers correlating completion with a runtime submit receipt.
pub fn connect(
    runtime: CodingRuntime,
    front_end: Arc<FrontEnd>,
    config: CodingAgentConfig,
    host_config: Option<Arc<dyn HostConfig>>,
    services: Arc<dyn HostServices>,
) -> Result<HostConnection, String> {
    let (connection, control) = attach_inner(
        runtime,
        front_end,
        config,
        host_config,
        false,
        true,
        services,
    )?;
    // 共享(`/webui` / `/sync` / `/app`)要的是这个 runtime 的句柄,而句柄不在
    // 宿主契约里——它是产品的东西。接上时交给那一层,它自己判断现在共享没有。
    control.services.remember_live(control.clone());
    Ok(connection)
}

/// [`connect`], for the full-screen UI, which asks `Readiness` as it starts.
///
/// The one difference: a runtime that started without a provider has already
/// queued its `ProviderUnavailable`, and that event would become a line at the
/// top of an empty conversation. This screen shows the reason on its status row
/// from the readiness answer instead, so the startup reason counts as said. A
/// provider lost later is still news. ACP asks no such question and keeps the
/// runtime's line, which is why this is not what [`connect`] does.
pub fn connect_screen(
    runtime: CodingRuntime,
    front_end: Arc<FrontEnd>,
    config: CodingAgentConfig,
    host_config: Option<Arc<dyn HostConfig>>,
    services: Arc<dyn HostServices>,
) -> Result<HostConnection, String> {
    let (connection, control) = attach(runtime, front_end, config, host_config, true, services)?;
    control.services.remember_live(control.clone());
    Ok(connection)
}

/// [`connect`], for a host that holds more than one runtime
/// (`crate::background`): the control comes back as itself. Shared event
/// publication checks the foreground runtime identity under the sharing lock.
pub fn attach(
    runtime: CodingRuntime,
    front_end: Arc<FrontEnd>,
    config: CodingAgentConfig,
    host_config: Option<Arc<dyn HostConfig>>,
    // The screen asks `Readiness` as it starts (see [`connect_screen`]).
    asks_readiness: bool,
    services: Arc<dyn HostServices>,
) -> Result<(HostConnection, Arc<RuntimeControl>), String> {
    attach_inner(
        runtime,
        front_end,
        config,
        host_config,
        asks_readiness,
        false,
        services,
    )
}

fn attach_inner(
    runtime: CodingRuntime,
    front_end: Arc<FrontEnd>,
    config: CodingAgentConfig,
    host_config: Option<Arc<dyn HostConfig>>,
    asks_readiness: bool,
    runtime_turns: bool,
    services: Arc<dyn HostServices>,
) -> Result<(HostConnection, Arc<RuntimeControl>), String> {
    let events = front_end
        .take_receiver()
        .ok_or("this front end is already connected")?;
    let CodingRuntime {
        handle,
        events: mut runtime_events,
        task,
        session,
    } = runtime;
    let mut working_dir = config.working_dir.clone();
    let control = Arc::new(RuntimeControl {
        handle: handle.clone(),
        session: Mutex::new(session.map(|s| s.id).unwrap_or_default()),
        config: Mutex::new(config),
        fingerprint: Mutex::new(host_config.as_ref().and_then(|source| source.fingerprint())),
        watchers: Mutex::new(Vec::new()),
        front_end: front_end.clone(),
        host_config,
        unavailable_said: Mutex::new(if asks_readiness {
            handle.provider_unavailable_reason()
        } else {
            None
        }),
        services: services.clone(),
    });

    // Runtime events, as the handle protocol says them.
    let out = front_end.events();
    let watched = control.clone();
    tokio::spawn(async move {
        let _task = task;
        while let Some(sequenced) = runtime_events.recv().await {
            // This is a presentation cache, not the runtime's authority. Mode
            // bindings can change the provider without a driver /model command.
            if matches!(&sequenced.event, CodingRuntimeEvent::ProviderChanged { .. }) {
                if let Ok(current) = watched.handle.configuration().await {
                    *watched.config.lock().expect("config poisoned") = current;
                }
            }
            // 共享着的话,网页端照这条事件画。挂没挂在那一侧判断,这里不设第二个
            // 开关——两个「现在共享着吗」的答案迟早会不一致。
            //
            // 只有屏幕上的那个 runtime 的事件才算:后台会话(`crate::background`)
            // 的回合不是共享出去的那段对话。
            // Check runtime identity under the sharing lock, not a flag read
            // before it: a foreground handover may happen between those reads.
            watched
                .services
                .publish_live(Live::runtime_id(watched.as_ref()), &sequenced);
            // A provider serving again, by either road back: a model switch
            // (`ProviderChanged`) or a reload — `/login`, onboarding — which
            // reprepares and reports `Reconfigured`. Losing it after that is
            // news, even for the reason already said. A `Reconfigured` that did
            // not bring one back costs at most saying the reason once more.
            if matches!(
                sequenced.event,
                CodingRuntimeEvent::ProviderChanged { .. }
                    | CodingRuntimeEvent::Reconfigured { .. }
            ) {
                watched.provider_serves();
            }
            match sequenced.event {
                // 运行时没了。走之前说一声 —— 此前这里直接 `break`,于是一个
                // 正在进行的回合永远停在「工作中」,而什么都不会再来。
                CodingRuntimeEvent::RuntimeStopped(exit) => {
                    tracing::info!(?exit, "the session's runtime stopped");
                    let _ = out.send(said(tr(SMsg::RuntimeStopped)));
                    break;
                }
                CodingRuntimeEvent::SessionChanged(changed) => {
                    working_dir = changed.working_dir;
                    let Some(session) = changed.session_id else {
                        continue;
                    };
                    let previous = std::mem::replace(
                        &mut *watched.session.lock().expect("session poisoned"),
                        session.clone(),
                    );
                    if previous != session {
                        watched.announce(HostEvent::SessionChanged {
                            session,
                            previous: (!previous.is_empty()).then_some(previous),
                        });
                    }
                }
                // Pushed, not polled. A status line that has to ask cannot
                // show a round counter moving, and a screen that polled would
                // be asking a busy runtime a question it already knows the
                // answer to. The payload is the one `Autonomy` answers with, so
                // the line and the command cannot disagree.
                CodingRuntimeEvent::GoalChanged(progress) => {
                    let session = watched.session.lock().expect("session poisoned").clone();
                    // 结束的时候说一句。徒有徽标消失的话,「达成了」和「判不了
                    // 算不算达成,停了」在屏上一模一样 —— 而第二种会被当成第一种。
                    // 别的停法不在这儿说:暂停带着原因留在目标状态里,
                    // 画目标的那一行会说。
                    //
                    // As an event, not as `said(..)`: that road is the error
                    // road, and a goal met came out red, read as a failure.
                    if let Some(met) = goal_ending(&progress) {
                        watched.announce(HostEvent::GoalEnded {
                            summary: Some(running_of_goal(progress.clone())),
                            session: session.clone(),
                            condition: progress.condition.clone(),
                            met,
                        });
                    }
                    watched.announce(HostEvent::Autonomy {
                        session,
                        running: active_goal(progress),
                    });
                }
                // 一句「接下来也许可以说」。回合自己结束之后采一次,由运行时
                // 按代/修订号过滤过 —— 这里只补上「是哪个会话的」,因为在一个
                // 会话里采到的建议不该出现在另一个会话的编辑区里。
                //
                // 走 `HostEvent` 而不是那条转成对话内容的路:没人说过这句话,
                // 它不是会话里的一条事实,不该进日志也不该进对话区。
                CodingRuntimeEvent::NextPromptSuggested {
                    session_id, text, ..
                } => {
                    let session = session_id.unwrap_or_else(|| {
                        watched.session.lock().expect("session poisoned").clone()
                    });
                    watched.announce(HostEvent::Suggested { session, text });
                }
                CodingRuntimeEvent::LoopChanged(progress) => {
                    let session = watched.session.lock().expect("session poisoned").clone();
                    watched.announce(HostEvent::Autonomy {
                        session,
                        running: active_loop(progress),
                    });
                }
                // The turn finished and its record did not. Both are said:
                // `TurnComplete` because the turn did finish, and this because
                // the log — the session's only authority — did not get it.
                // Before this, only ACP heard about it (as an internal error)
                // and the screen heard nothing at all.
                CodingRuntimeEvent::TurnFinished(completion) => {
                    // 完了告诉一声。发在这儿而不是屏幕上:弹窗和铃声是操作系统
                    // 的事,而屏幕碰不到操作系统(`gates/tui-layers.sh`)。「刚才有没有
                    // 人在看」由屏幕那边的焦点事件存进同一个全局,这里只读。
                    notify_turn(&watched, &working_dir, &completion);
                    if let Some(message) = persistence_failure(&completion) {
                        let session = watched.session.lock().expect("session poisoned").clone();
                        watched.announce(HostEvent::PersistenceFailed { session, message });
                    }
                    // The turn's own completion still goes through the one
                    // mapping, because the turn did complete.
                    let (turn_id, reason) = match completion {
                        TurnCompletion::Completed {
                            turn_id, reason, ..
                        }
                        | TurnCompletion::SnapshotUnavailable {
                            turn_id, reason, ..
                        } => (turn_id, reason),
                    };
                    if out
                        .send(AgentEvent::TurnComplete {
                            turn: runtime_turns.then_some(turn_id),
                            reason,
                            provider_failure: None,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                CodingRuntimeEvent::Agent(AgentEvent::TurnStarted { .. }) if !runtime_turns => {
                    if out.send(AgentEvent::TurnStarted { turn: None }).is_err() {
                        break;
                    }
                }
                CodingRuntimeEvent::ProviderUnavailable { reason, forced } => {
                    if !watched.tell_unavailable(reason) {
                        continue;
                    }
                    watched.redescribe();
                    if let Some(event) =
                        translate(CodingRuntimeEvent::ProviderUnavailable { reason, forced })
                    {
                        if out.send(event).is_err() {
                            break;
                        }
                    }
                }
                CodingRuntimeEvent::ProviderChanged { .. }
                | CodingRuntimeEvent::Reconfigured { .. } => watched.redescribe(),
                CodingRuntimeEvent::ReasoningEffortChanged {
                    effort, transition, ..
                } => {
                    if let Some(transition) = transition {
                        let session = watched.session.lock().expect("session poisoned").clone();
                        watched.announce(HostEvent::ReasoningEffortPending {
                            session,
                            previous: transition.previous,
                            effort,
                            next_turn: transition.next_turn,
                        });
                    }
                    watched.redescribe();
                }
                // How much the session may do without asking is session state,
                // not a fact in the log — so a screen draws it from here or not
                // at all. Pushed rather than polled, like the two above: the
                // mode moves under the person's hands when their own Shift+Tab
                // (or `/mode`) asks for it, and a screen that had to ask back
                // would be one frame behind its own keystroke.
                CodingRuntimeEvent::ProviderSelectionPending {
                    current: Some(current),
                } => {
                    let session = watched.session.lock().expect("config poisoned").clone();
                    watched.announce(HostEvent::ModelSelectionPending {
                        session,
                        current_model: current.model,
                    });
                }
                CodingRuntimeEvent::ModeChanged { mode } => {
                    let session = watched.session.lock().expect("session poisoned").clone();
                    watched.announce(HostEvent::ModeChanged {
                        session,
                        mode: host_mode(mode),
                    });
                }
                CodingRuntimeEvent::QueueChanged { items, removed } => {
                    let session = watched.session.lock().expect("session poisoned").clone();
                    watched.announce(queue_event(session, items, removed));
                }
                other => {
                    // 在等人拿主意。这是另一种“活停在这儿了”,而人很可能已经去
                    // 干别的了 —— 正是通知存在的理由。
                    if let CodingRuntimeEvent::Request(request) = &other {
                        notify_waiting(&watched, &working_dir, request);
                    }
                    if let Some(event) = translate(other) {
                        if out.send(event).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    // Commands, as runtime calls.
    let (commands, mut command_rx) = mpsc::unbounded_channel::<AgentCommand>();
    let out = front_end.events();
    let front = front_end.clone();
    let command_control = control.clone();
    tokio::spawn(async move {
        while let Some(command) = command_rx.recv().await {
            let (receipt, command) = match command {
                AgentCommand::Tagged { id, command } => (Some(id), command.untagged()),
                AgentCommand::Invoke { ref id, .. } => (Some(id.clone()), command),
                other => (None, other),
            };
            // A team member's, not the runtime's: reached in the App, the way
            // the harness's own pump reaches it (`docs/adr/0023` §4, §8).
            let command = match command {
                AgentCommand::To { session, command } => {
                    let (receipt, inner) = match *command {
                        AgentCommand::Tagged { id, command } => (Some(id), command.untagged()),
                        other => (receipt, other.untagged()),
                    };
                    let answered = match front.app() {
                        None => Err((CommandError::Unavailable, None)),
                        Some(app) => atomcode_harness::plugins::handle::command_member(
                            &app,
                            &session,
                            inner,
                            receipt.as_ref(),
                            &front.forwarded(),
                            &out,
                        )
                        .map_err(|error| (error, None)),
                    };
                    match answered {
                        // Its receipt comes when the member takes it.
                        Ok(None) => {}
                        Ok(Some(turn)) => reply(&out, receipt, Ok(turn)),
                        Err(refused) => reply(&out, receipt, Err(refused)),
                    }
                    continue;
                }
                AgentCommand::Invoke {
                    id,
                    session,
                    name,
                    args,
                    images,
                } => {
                    let found = front
                        .app()
                        .ok_or(CommandError::Unavailable)
                        .and_then(|app| {
                            atomcode_harness::plugins::handle::catalog_command(
                                &app, &session, &name,
                            )
                        });
                    // Lead input uses the coding runtime's VL boundary. Member
                    // commands keep their own native inbox, like member messages.
                    let lead = command_control
                        .session
                        .lock()
                        .expect("session poisoned")
                        .clone();
                    if !images.is_empty() && session == lead {
                        // Queue before spawning, so a following Cancel cannot overtake
                        // this input. Keep the command pump free during recognition.
                        let submitted = handle.submit_catalog(
                            id.clone(),
                            session,
                            name,
                            UserInput { text: args, images },
                        );
                        let out = out.clone();
                        tokio::spawn(async move {
                            let (failed, queued, output) = match submitted.await {
                                Ok(atomcode_coding::SubmitReceipt::NotSent { .. }) => {
                                    reply(&out, receipt, Err((CommandError::NotRunning, None)));
                                    (true, false, "Command input cancelled".to_string())
                                }
                                Ok(_) => (false, true, String::new()),
                                Err(error) => {
                                    let message = error.to_string();
                                    reply(
                                        &out,
                                        receipt,
                                        Err((command_error(error), Some(message.clone()))),
                                    );
                                    (true, false, message)
                                }
                            };
                            let _ = out.send(AgentEvent::Invoked {
                                id,
                                output,
                                queued,
                                failed: Some(failed),
                            });
                        });
                        continue;
                    }
                    match found {
                        Ok((target, command)) => {
                            reply(&out, receipt, Ok(None));
                            atomcode_harness::plugins::handle::run_catalog_command(
                                target,
                                command,
                                id,
                                args,
                                images,
                                out.clone(),
                            );
                        }
                        Err(error) => reply(&out, receipt, Err((error, None))),
                    }
                    continue;
                }
                other => other,
            };
            // A message is answered by the turn that claims it, under the id its
            // command carried (`AgentEvent::Accepted`, or `Rejected` for what a
            // stop withdrew). A reply here as well would be a second, earlier
            // answer naming the same command — and the one a front end believes,
            // because it arrives first. A refusal still says so below: that is
            // the half `run` cannot defer.
            //
            // The two message commands are claimed at different moments, and
            // that difference is the whole of this window: a plain `SendMessage`
            // enters the running turn's steer buffer and is claimed at that
            // turn's next step, while a context-bearing one is queued for the
            // *next* turn (the runtime says why at its own
            // `SendMessageWithContext` arm). Both end up answered — by the claim,
            // or by the stop that withdraws a message still in the inbox — so
            // the wait runs to the next turn's start at the latest, and a front
            // end's "sent and not yet taken" set is telling the truth while it
            // lasts.
            let answered_by_the_turn = matches!(
                command,
                AgentCommand::SendMessage { .. } | AgentCommand::SendMessageWithContext { .. }
            );
            let stop = matches!(command, AgentCommand::Shutdown);
            let answered = run(&handle, &front, &out, command, receipt.as_ref(), &services).await;
            match answered {
                Ok(_) if answered_by_the_turn => {}
                other => reply(&out, receipt, other),
            }
            if stop {
                break;
            }
        }
    });

    let session = control.session.lock().expect("session poisoned").clone();
    Ok((
        HostConnection {
            session,
            commands,
            events,
            control: control.clone(),
        },
        control,
    ))
}

impl Live for RuntimeControl {
    fn runtime_id(&self) -> usize {
        self as *const Self as usize
    }
    fn provider_info(&self) -> Result<(String, String), String> {
        let config = self.config.lock().expect("config poisoned");
        let provider = config.provider_name.clone();
        let fingerprint = config
            .subagent_config
            .as_ref()
            .map(|source| {
                atomcode_config::provider_fingerprint::provider_fingerprint(source, &provider)
            })
            .transpose()?
            .unwrap_or_default();
        Ok((provider, fingerprint))
    }
    fn handle(&self) -> atomcode_coding::CodingRuntimeHandle {
        self.handle.clone()
    }
    fn session(&self) -> String {
        self.session.lock().expect("session poisoned").clone()
    }
    fn working_dir(&self) -> std::path::PathBuf {
        self.config
            .lock()
            .expect("config poisoned")
            .working_dir
            .clone()
    }
}

/// What happened to a command: taken, or refused and why.
type Answered = Result<Option<u64>, (CommandError, Option<String>)>;

fn reply(out: &mpsc::UnboundedSender<AgentEvent>, receipt: Option<CommandId>, answered: Answered) {
    match (receipt, answered) {
        (Some(command), Ok(turn)) => {
            let _ = out.send(AgentEvent::Accepted {
                command,
                turn,
                steered: false,
            });
        }
        (Some(command), Err((error, message))) => {
            // A Busy receipt already contains the user-facing reason.
            let reason_in_receipt = matches!(
                &error,
                CommandError::Busy { reason } if message.as_ref() == Some(reason)
            );
            let _ = out.send(AgentEvent::Rejected { command, error });
            // 宿主自己的话,当它有的时候。此前这一半被 `_` 丢掉 ——
            // 而它比 `Rejected` 带的分类具体得多:`Unavailable` 把「没登录」、
            // 「正在换 provider」攼成了同一个词,而这两件事该做的是不同的。
            if let Some(message) = message.filter(|m| !reason_in_receipt && !m.trim().is_empty()) {
                let _ = out.send(said(message.into()));
            }
        }
        // Nobody asked for a receipt, so a failure a person should see is said
        // the way every other failure is. **Every** failure: a command refused
        // without a word is a refusal the front end cannot read, and a front
        // end that wrote a provisional state on the strength of having asked
        // is left holding it. That is the shape of the stop button that looked
        // pressed and did nothing — `esc` sends a bare `Cancel` (no receipt),
        // the screen says 正在停止, and only an *event* takes that back. When
        // an arm has no specific reason, say what the error class was rather
        // than nothing at all.
        (None, Err((error, message))) => {
            let _ = out.send(AgentEvent::Error {
                message: message.unwrap_or_else(|| refused_words(&error)),
                http_status: None,
                code: None,
                retryable: None,
                // 一条被拒的命令:没有回合收尾会再说一遍它。
                retry_after_secs: None,
                ends_turn: false,
            });
        }
        (None, Ok(_)) => {}
    }
}

/// A refusal in words, for a front end that was sent no receipt and so has only
/// this channel to hear it on.
fn refused_words(error: &CommandError) -> String {
    match error {
        CommandError::StaleQuestion => tr(SMsg::RefusedStaleQuestion).into(),
        CommandError::NotRunning => tr(SMsg::RefusedNotRunning).into(),
        CommandError::Unavailable => tr(SMsg::RefusedUnavailable).into(),
        CommandError::Busy { reason } => reason.clone(),
        CommandError::NotFound => tr(SMsg::HostNotFound).into(),
        // `CommandError` is `non_exhaustive`: a refusal added later still has
        // to reach the person as *something*.
        _ => tr(SMsg::RefusedUnsupported).into(),
    }
}

#[cfg(test)]
mod scope_tests {
    use super::scope_sessions;
    use atomcode_host_api::StoredSession;

    fn at(dir: &str) -> (String, StoredSession) {
        in_bucket(dir, &format!("bucket-of{dir}"))
    }

    fn in_bucket(dir: &str, bucket: &str) -> (String, StoredSession) {
        (
            bucket.into(),
            StoredSession {
                id: dir.into(),
                working_dir: Some(dir.into()),
                ..Default::default()
            },
        )
    }

    #[test]
    fn a_folder_with_its_own_sessions_sees_only_those() {
        let all = vec![at("/a"), at("/b"), at("/a")];
        let scoped = scope_sessions(all, Some("/a"), Some("bucket-of/a"));
        assert_eq!(scoped.len(), 2, "only /a's own: {scoped:?}");
        assert!(scoped
            .iter()
            .all(|s| s.working_dir.as_deref() == Some("/a")));
    }

    #[test]
    fn an_empty_project_does_not_offer_other_projects() {
        let all = vec![at("/old-name"), at("/other")];
        let scoped = scope_sessions(all, Some("/new-name"), Some("bucket-of/new-name"));
        assert!(scoped.is_empty());
    }

    #[test]
    fn a_matching_recorded_directory_does_not_override_the_storage_bucket() {
        let all = vec![in_bucket("/a", "foreign"), in_bucket("/a", "here")];
        assert_eq!(scope_sessions(all, Some("/a"), Some("here")).len(), 1);
    }

    #[test]
    fn no_cwd_means_everything() {
        let all = vec![at("/a"), at("/b")];
        assert_eq!(scope_sessions(all, None, None).len(), 2);
    }

    /// A renamed folder pinned back to its old bucket keeps seeing the sessions
    /// it had under the old name after it gets one of its own: they carry the
    /// old dir, but they are in this folder's bucket.
    #[test]
    fn a_renamed_folder_keeps_its_old_sessions_after_starting_a_new_one() {
        let all = vec![
            in_bucket("/old-name", "pinned"),
            in_bucket("/new-name", "pinned"),
            in_bucket("/other", "elsewhere"),
        ];
        let scoped = scope_sessions(all, Some("/new-name"), Some("pinned"));
        let dirs: Vec<_> = scoped
            .iter()
            .filter_map(|s| s.working_dir.as_deref())
            .collect();
        assert_eq!(dirs, ["/old-name", "/new-name"]);
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::{command_error, refused_words, reply, tr, RuntimeError, SMsg};
    use atomcode_kernel::event::{AgentEvent, CommandError};

    /// A refusal is said even when the command carried no receipt.
    ///
    /// `esc` sends a bare `Cancel` — no receipt — and the screen has already
    /// written 正在停止 by the time the runtime answers. Only an *event* takes
    /// that claim back, so a refusal that produced none left the stop button
    /// looking pressed while the turn ran on: the reported "按 esc 没反应,
    /// 一直显示正在停止". The words matter as much as the event: they are how a
    /// person (and whoever reads the report) learns *why* the stop was refused.
    #[test]
    fn a_refusal_without_a_receipt_is_still_said() {
        let (out, mut events) = tokio::sync::mpsc::unbounded_channel();
        reply(&out, None, Err((CommandError::Unavailable, None)));
        let event = events
            .try_recv()
            .expect("a refusal nobody holds a receipt for must not be swallowed");
        assert!(
            matches!(event, AgentEvent::Error { ref message, .. }
                if message == &refused_words(&CommandError::Unavailable)),
            "{event:?}"
        );
    }

    /// The negative control: a command that WAS taken says nothing.
    ///
    /// Otherwise every keystroke that reached the runtime would paint an error,
    /// and the event above would prove nothing about refusals in particular.
    #[test]
    fn a_command_that_was_taken_says_nothing() {
        let (out, mut events) = tokio::sync::mpsc::unbounded_channel();
        reply(&out, None, Ok(None));
        assert!(events.try_recv().is_err(), "nothing happened to report");
    }

    /// A receipt still comes back as a receipt, not as an error line: a driver
    /// that asked for an id is matching on it.
    #[test]
    fn a_refusal_with_a_receipt_is_answered_with_the_receipt() {
        let (out, mut events) = tokio::sync::mpsc::unbounded_channel();
        let reason = tr(SMsg::RuntimeCancellationPending).into_owned();
        reply(
            &out,
            Some("c-1".into()),
            Err((
                command_error(RuntimeError::CancellationPending),
                Some(reason.clone()),
            )),
        );
        let event = events.try_recv().expect("the receipt is owed an answer");
        assert!(
            matches!(event, AgentEvent::Rejected { ref command, error: CommandError::Busy { reason: ref actual } }
                if command == "c-1" && actual == &reason),
            "{event:?}"
        );
        assert!(
            events.try_recv().is_err(),
            "the receipt already carries the reason"
        );
    }
}

/// Deliver one message through the runtime, naming the driver's send when it has
/// a name.
///
/// The name is what the harness answers the claimed message by — the turn that
/// took it, or the withdrawal a stop made — so a front end that gave one is told
/// about its own send instead of having to recognise it by the words it sent.
async fn submit_named(
    handle: &CodingRuntimeHandle,
    receipt: Option<&CommandId>,
    input: UserInput,
) -> Result<atomcode_coding::SubmitReceipt, RuntimeError> {
    match receipt {
        Some(id) => handle.submit_tagged(id.clone(), input).await,
        None => handle.submit(input).await,
    }
}

/// Forward a prompt and return the same runtime receipt used to identify its terminal.
pub async fn submit_frontend_message(
    handle: &CodingRuntimeHandle,
    receipt: Option<&CommandId>,
    input: UserInput,
    services: &dyn HostServices,
) -> Result<atomcode_coding::SubmitReceipt, RuntimeError> {
    let result = submit_named(handle, receipt, input.clone()).await?;
    // Only echo input that reached the agent, including when a picture was recognized.
    if !matches!(result, atomcode_coding::SubmitReceipt::NotSent { .. }) {
        services.echo_local_input(&input);
    }
    Ok(result)
}

async fn run(
    handle: &CodingRuntimeHandle,
    front: &FrontEnd,
    out: &mpsc::UnboundedSender<AgentEvent>,
    command: AgentCommand,
    receipt: Option<&CommandId>,
    services: &Arc<dyn HostServices>,
) -> Answered {
    let refused = |error: RuntimeError| {
        let message = match error {
            RuntimeError::Busy => tr(SMsg::RuntimeBusy).into_owned(),
            RuntimeError::CancellationPending => tr(SMsg::RuntimeCancellationPending).into_owned(),
            // The same sentence the screen was told when the provider went,
            // in the person's language — not the runtime's English `Display`.
            RuntimeError::ProviderUnavailable(reason) => match readiness_for(Some(reason)) {
                HostReply::Readiness { why: Some(why), .. } => why,
                _ => error.to_string(),
            },
            _ => error.to_string(),
        };
        (command_error(error), Some(message))
    };
    match command {
        AgentCommand::SendMessage { text, images } => {
            let input = UserInput { text, images };
            match submit_frontend_message(handle, receipt, input, services.as_ref()).await {
                // 收下了,但这条消息一步都没进 agent(识图途中被停)。回执的终态就答
                // 在调用方这一趟:拿着回执的驱动器等的是它,而不是一个永远不会来
                // 认领这条消息的回合。不回显 —— 没送出去的话不该出现在别人的屏上。
                Ok(atomcode_coding::SubmitReceipt::NotSent { .. }) => {
                    Err((CommandError::NotRunning, None))
                }
                Ok(_) => Ok(None),
                Err(error) => Err(refused(error)),
            }
        }
        AgentCommand::SendMessageWithContext {
            text,
            images,
            context,
        } => {
            handle
                .queue_local_context(atomcode_coding::runtime::LocalContextInput {
                    content: context,
                })
                .await
                .map_err(refused)?;
            match submit_named(handle, receipt, UserInput { text, images }).await {
                Ok(atomcode_coding::SubmitReceipt::NotSent { .. }) => {
                    Err((CommandError::NotRunning, None))
                }
                Ok(_) => Ok(None),
                Err(error) => Err(refused(error)),
            }
        }
        AgentCommand::Respond { id, value } => handle
            .respond(id, value)
            .await
            .map(|_| None)
            .map_err(|error| (command_error(error), None)),
        // A stop the runtime could not take is said out loud: the screen has
        // already written 正在停止 by the time this comes back, and an event is
        // the only thing that can take that back. `refused` carries the
        // runtime's own words (unavailable / delivery failed / …) instead of
        // collapsing them to a bare class name.
        AgentCommand::Cancel => handle.cancel().await.map(|_| None).map_err(refused),
        AgentCommand::Compact { focus } => handle.compact(focus).map(|_| None).map_err(|_| {
            (
                CommandError::Unavailable,
                Some("compaction is unavailable right now".into()),
            )
        }),
        AgentCommand::Snapshot => {
            let snapshot = handle.snapshot().await.map_err(refused)?;
            let _ = out.send(AgentEvent::Snapshot {
                snapshot: (*snapshot).clone(),
            });
            Ok(None)
        }
        AgentCommand::Subscribe { session, from } => {
            // No App yet: the runtime is waiting for a provider and mounts one
            // when it can serve. Kept rather than refused — the front end asked
            // once, when it opened, and a refusal then left it fed nothing of
            // its own session after the provider came.
            let Some(app) = front.app() else {
                front.feed().expect(&session, from);
                // An App may have mounted since the look above, and scanned
                // for waiting subscriptions before this one was waiting.
                if let Some(app) = front.app() {
                    front.feed().open_expected(&app, &session);
                }
                return Ok(None);
            };
            match front.feed().subscribe_to(&app, &session, from) {
                Ok(()) => Ok(None),
                // A member that is gone, from its kept log.
                Err(CommandError::NotFound) => front
                    .feed()
                    .replay_kept(&app, &session, from)
                    .await
                    .map(|_| None)
                    .map_err(|error| (error, None)),
                Err(error) => Err((error, None)),
            }
        }
        AgentCommand::Unsubscribe { session } => {
            front.feed().unsubscribe(&session);
            Ok(None)
        }
        AgentCommand::Shutdown => {
            let _ = handle.shutdown().await;
            Ok(None)
        }
        _ => Err((CommandError::Unsupported, None)),
    }
}

/// A runtime event in the handle protocol's words, when the front end is owed
/// one. Session changes and descriptions are handled by the caller.
/// Why the turn's record could not be kept, when it could not be.
///
/// A turn that finished and a turn whose record was written are two different
/// claims, and this is the second one. `None` is the ordinary case.
fn persistence_failure(completion: &TurnCompletion) -> Option<String> {
    match completion {
        TurnCompletion::Completed { .. } => None,
        TurnCompletion::SnapshotUnavailable { error, .. } => Some(error.message.clone()),
    }
}

/// What the staleness guard can conclude when there is no App to read a log
/// from (`RuntimeControl::fresh`).
///
/// Two situations look identical from the call site and must not be answered
/// the same way. A front end that **has** fed an App and is not feeding one now
/// is between Apps: its caller's position cannot be checked, and letting the
/// command through would assume exactly what the guard exists to verify. A
/// front end that has **never** fed one keeps no log at all — a protocol server
/// with no screen — so there is nothing for a caller to be stale against, which
/// is the same situation as a session the feed has never seen and is allowed
/// for the same reason.
///
/// Before this was distinguished, such a front end could never undo anything.
fn without_a_log(apps_fed: u64) -> Result<(), HostError> {
    if apps_fed == 0 {
        Ok(())
    } else {
        Err(HostError::Unavailable)
    }
}

fn active_goal(goal: atomcode_coding::GoalProgress) -> Option<atomcode_host_api::Running> {
    (goal.terminal.is_none() || goal.phase == atomcode_coding::GoalPhase::PausedAtCap)
        .then(|| running_of_goal(goal))
}

fn active_loop(progress: atomcode_coding::LoopProgress) -> Option<atomcode_host_api::Running> {
    progress.active.then(|| running_of_loop(progress))
}

/// A goal, as the contract says a self-driving session.
fn running_of_goal(goal: atomcode_coding::GoalProgress) -> atomcode_host_api::Running {
    use atomcode_host_api::GoalStage;
    let stage = if matches!(
        goal.phase,
        atomcode_coding::GoalPhase::Satisfied | atomcode_coding::GoalPhase::Ended
    ) {
        None
    } else {
        Some(if !goal.active {
            GoalStage::Paused
        } else if let Some(recovery) = &goal.recovery {
            match recovery.kind {
                atomcode_coding::GoalRecoveryKind::Evaluator => GoalStage::Evaluating,
                atomcode_coding::GoalRecoveryKind::Provider => GoalStage::Recovering,
            }
        } else if goal.round > 0 {
            GoalStage::Continuing
        } else {
            GoalStage::Working
        })
    };
    let paused = matches!(
        goal.phase,
        atomcode_coding::GoalPhase::Paused | atomcode_coding::GoalPhase::PausedAtCap
    );
    atomcode_host_api::Running {
        goal_stage: stage,
        goal_detail: (stage == Some(GoalStage::Continuing))
            .then(|| goal.last_reason.clone())
            .flatten(),
        usage: goal
            .report
            .usage
            .map(|usage| atomcode_host_api::TokenTotals {
                input: usage.input,
                output: usage.output,
                cached: usage.cached,
            }),
        recovering: goal.active && goal.recovery.is_some(),
        waiting_for_quota: goal.active
            && goal.recovery.as_ref().is_some_and(|r| r.waiting_for_quota),
        retry_in_secs: goal
            .recovery
            .as_ref()
            .filter(|_| goal.active)
            .map(|r| r.retry_in_secs),
        kind: "goal".into(),
        what: goal.condition,
        round: goal.round,
        of: goal.max_rounds,
        elapsed_secs: goal.elapsed_secs,
        paused: paused.then(|| {
            goal.last_reason
                .unwrap_or_else(|| format!("{:?}", goal.phase))
        }),
    }
}

/// A loop, the same way. No `of`: a loop repeats until it is stopped.
fn running_of_loop(looping: atomcode_coding::LoopProgress) -> atomcode_host_api::Running {
    atomcode_host_api::Running {
        usage: None,
        recovering: looping.active && looping.recovery.is_some(),
        waiting_for_quota: looping.active
            && looping
                .recovery
                .as_ref()
                .is_some_and(|r| r.waiting_for_quota),
        retry_in_secs: looping
            .recovery
            .as_ref()
            .filter(|_| looping.active)
            .map(|r| r.retry_in_secs),
        goal_stage: None,
        goal_detail: None,
        kind: "loop".into(),
        what: looping.label,
        round: looping.round,
        of: None,
        elapsed_secs: looping.elapsed_secs,
        paused: (!looping.active).then(|| tr(SMsg::HostHeld).into_owned()),
    }
}

/// The mode a *person* means, for the one this runtime calls it.
///
/// `Ask` is `Build`: the contract names what a person chooses and the runtime
/// names what it does. One function for both directions — who a mode reaches
/// the runtime and what the runtime reports back — because two tables would be
/// two chances to map one of the four onto the wrong side.
fn host_mode(mode: atomcode_coding::RuntimeMode) -> atomcode_host_api::Mode {
    use atomcode_host_api::Mode;
    match mode {
        atomcode_coding::RuntimeMode::Plan => Mode::Plan,
        atomcode_coding::RuntimeMode::Build => Mode::Ask,
        atomcode_coding::RuntimeMode::AcceptEdits => Mode::AcceptEdits,
        atomcode_coding::RuntimeMode::Auto => Mode::Auto,
    }
}

/// The same table the other way round, for [`HostCommand::SetMode`].
fn runtime_mode(mode: atomcode_host_api::Mode) -> atomcode_coding::RuntimeMode {
    use atomcode_coding::RuntimeMode;
    match mode {
        atomcode_host_api::Mode::Plan => RuntimeMode::Plan,
        atomcode_host_api::Mode::Ask => RuntimeMode::Build,
        atomcode_host_api::Mode::AcceptEdits => RuntimeMode::AcceptEdits,
        atomcode_host_api::Mode::Auto => RuntimeMode::Auto,
    }
}

/// The state a management screen draws, derived from the runtime's facts.
///
/// `Disabled` and `NeedsAuthentication` are derived here rather than reported by
/// the connection, because neither is a connection outcome: one is the file's
/// `disabled: true`, the other is whether the token store holds a usable token —
/// and a server with no credentials is never attempted, so there is no status to
/// report it.
fn to_mcp_state(facts: &atomcode_coding::McpRowFacts) -> atomcode_host_api::McpServerState {
    use atomcode_capabilities::mcp::ServerStatus;
    use atomcode_host_api::McpServerState;
    if facts.disabled {
        return McpServerState::Disabled;
    }
    if facts.oauth && !facts.authenticated {
        return McpServerState::NeedsAuthentication;
    }
    match &facts.status {
        ServerStatus::Connecting => McpServerState::Connecting,
        ServerStatus::Connected => McpServerState::Connected,
        ServerStatus::BlockedUntrusted => McpServerState::Untrusted,
        ServerStatus::Failed(message) => McpServerState::Failed {
            message: message.clone(),
        },
        ServerStatus::Disconnected => McpServerState::Disconnected,
    }
}

/// How a server is reached, and nothing else about it: the capability types
/// carry a stdio server's `env` and an HTTP server's `headers`, which are where
/// credentials live, and neither belongs on a screen.
fn to_mcp_transport(facts: &atomcode_coding::McpRowFacts) -> atomcode_host_api::McpTransport {
    use atomcode_capabilities::mcp::McpTransportKind;
    use atomcode_host_api::McpTransport;
    match facts.transport {
        McpTransportKind::Stdio => {
            let (command, args) = facts.command.clone().unwrap_or_default();
            McpTransport::Stdio {
                command,
                args,
                timeout_ms: None,
            }
        }
        McpTransportKind::Http => McpTransport::Http {
            url: facts.url.clone().unwrap_or_default(),
            timeout_ms: None,
        },
    }
}

/// Whether it authenticates, and whether it currently can.
fn to_mcp_auth(facts: &atomcode_coding::McpRowFacts) -> atomcode_host_api::McpAuth {
    use atomcode_host_api::McpAuth;
    if facts.oauth {
        McpAuth::OAuth {
            authenticated: facts.authenticated,
        }
    } else {
        McpAuth::None
    }
}

/// The wire action onto the runtime's own.
///
/// Two enums, one table: `atomcode-coding` does not depend on the contract crate,
/// so each layer keeps its own copy and this is where they meet — the same split
/// as `McpRowFacts` → `McpRow`, read the other way.
///
/// `None` is "this build does not know that action". `McpAction` is
/// `#[non_exhaustive]` and is declared in a different crate, so a front end built
/// against a newer contract can name one this binary has never heard of — and
/// **every one of these writes into the person's file**, so folding an unknown
/// one onto a neighbouring action would perform the wrong write. The caller
/// refuses instead of mapping it.
fn to_mcp_action(
    action: atomcode_host_api::McpAction,
) -> Option<atomcode_coding::parts::McpAction> {
    use atomcode_coding::parts::McpAction as Runtime;
    use atomcode_host_api::McpAction;
    match action {
        McpAction::PauseAll => Some(Runtime::PauseAll),
        McpAction::ResumeAll => Some(Runtime::ResumeAll),
        McpAction::Reconnect => Some(Runtime::Reconnect),
        McpAction::CancelReconnect => Some(Runtime::CancelReconnect),
        McpAction::Trust => Some(Runtime::Trust),
        McpAction::Untrust => Some(Runtime::Untrust),
        McpAction::Logout => Some(Runtime::Logout),
        McpAction::Enable => Some(Runtime::Enable),
        McpAction::Disable => Some(Runtime::Disable),
        // The wildcard `#[non_exhaustive]` requires. It maps nothing: see above.
        _ => None,
    }
}

/// The file a server is defined in, when one is. `None` is a driver-supplied
/// server, which never had a file — not "not found".
fn mcp_config_path(facts: &atomcode_coding::McpRowFacts) -> Option<String> {
    facts
        .config_path
        .as_ref()
        .map(|path| path.display().to_string())
}

/// One row of the list: the facts a screen groups and counts by.
fn to_mcp_row(facts: atomcode_coding::McpRowFacts) -> atomcode_host_api::McpRow {
    use atomcode_host_api::McpRow;
    let state = to_mcp_state(&facts);
    let config_path = mcp_config_path(&facts);
    McpRow {
        name: facts.name,
        state,
        source: facts.source.as_str().to_string(),
        tool_count: facts.tool_count,
        config_path,
    }
}

/// Everything the detail page shows about one server.
fn to_mcp_detail(facts: atomcode_coding::McpRowFacts) -> atomcode_host_api::McpServerDetail {
    use atomcode_host_api::McpServerDetail;
    let state = to_mcp_state(&facts);
    let transport = to_mcp_transport(&facts);
    let auth = to_mcp_auth(&facts);
    let config_path = mcp_config_path(&facts);
    McpServerDetail {
        name: facts.name,
        state,
        source: facts.source.as_str().to_string(),
        transport,
        auth,
        tool_count: facts.tool_count,
        config_path,
    }
}

fn translate(event: CodingRuntimeEvent) -> Option<AgentEvent> {
    match event {
        CodingRuntimeEvent::Agent(event) => Some(event),
        // Deferred questions are available through /goal questions and answer.
        // Opening another blocking composer card would hide ongoing work.
        CodingRuntimeEvent::Request(request)
            if atomcode_capabilities::tools::request_user_input::is_continued_question(
                &request.kind,
                &request.payload,
            ) =>
        {
            None
        }
        CodingRuntimeEvent::RequestResolved { id, .. } => Some(AgentEvent::RequestWithdrawn { id }),
        CodingRuntimeEvent::Request(request) => Some(AgentEvent::Request {
            id: request.id,
            kind: request.kind,
            payload: request.payload,
        }),
        CodingRuntimeEvent::CompactionStarted { trigger } => {
            Some(AgentEvent::CompactionStarted { trigger })
        }
        CodingRuntimeEvent::CompactionFinished { completion } => match completion {
            CompactionCompletion::Completed(outcome) => Some(AgentEvent::Compacted {
                diagnostic: outcome.diagnostic,
                trigger: outcome.trigger,
                epoch: outcome.epoch,
                removed: outcome.removed_messages,
                bytes_before: outcome.bytes_before,
                bytes_after: outcome.bytes_after,
                committed: outcome.committed,
                snapshot: None,
            }),
            CompactionCompletion::Failed { trigger, error } => {
                Some(AgentEvent::CompactionFailed { trigger, error })
            }
            // 打断了也要说。不说的话屏上只是「开始压缩」后面什么都没有,
            // 而上下文还是原来那么长 —— 下一句话照样会撞上它。
            CompactionCompletion::Interrupted { .. } => Some(said(tr(SMsg::CompactionInterrupted))),
        },
        // Something to know, not something that failed: the turn goes on.
        CodingRuntimeEvent::ControllerWarning(message) => Some(AgentEvent::Hint(message)),
        CodingRuntimeEvent::PersistenceWarning(message) => Some(AgentEvent::Error {
            message,
            http_status: None,
            code: None,
            retryable: None,
            // 警告:回合照跑,收尾块不会再说它一遍。
            retry_after_secs: None,
            ends_turn: false,
        }),
        // 识图失败。此前屏上只剩一个 `[图片识别失败]` 标记,原因和怎么
        // 办都在这条事件里,而这条事件掉进了 `_ => None`。
        CodingRuntimeEvent::VisionPreprocessFailed { reason } => {
            Some(said(tr(SMsg::VisionFailedBecause { reason: &reason })))
        }
        // 没有可用的 provider。话与「改去哪里」都已经有现成的 ——
        // `readiness_for` 就是干这个的,只是只在开屏那一次被问过。
        // The explicit sign-out command already confirms success in the transcript.
        CodingRuntimeEvent::ProviderUnavailable {
            reason: ProviderUnavailableReason::SignedOut,
            ..
        } => None,
        CodingRuntimeEvent::ProviderUnavailable { reason, .. } => {
            match readiness_for(Some(reason)) {
                HostReply::Readiness { why: Some(why), .. } => Some(said(why.into())),
                _ => None,
            }
        }
        _ => None,
    }
}

/// 这次值不值得往下走到通知那一步。
///
/// 一处,两个发送点共用:两个开关各管一半(一个弹窗、一个响铃),而"两个都关着"
/// 是唯一一种连算都不用算的情形。分开写两遍,迟早有一个漏掉其中一个开关。
fn would_notify(cfg: &atomcode_config::config::NotificationConfig) -> bool {
    cfg.enabled || cfg.bell
}

/// 停下的理由,映成通知里的那一档。
///
/// 共用一份:headless 和交互那一侧对同一批理由必须说同一句话,否则
/// 同一次停下在两个入口会是两种说法。
pub fn notify_stop_reason(
    reason: atomcode_kernel::event::StopReason,
) -> atomcode_capabilities::notify::NotifyStopReason {
    use atomcode_capabilities::notify::NotifyStopReason as N;
    use atomcode_kernel::event::StopReason as T;
    match reason {
        T::Stopped => N::Natural,
        T::Cancelled => N::Cancelled,
        T::MaxRounds | T::MaxContinuations => N::TurnLimit,
        T::RepeatLoop | T::ToolLoopDetected => N::StepLimit,
        T::ProviderError | T::InternalError | T::Timeout | T::PromptRejected | T::RateLimited => {
            N::Error
        }
        _ => N::Error,
    }
}

/// 一回合完了,告诉人一声 —— 如果他说要的话。
///
/// `notifications.enabled` / `notifications.bell` 两个开关一直在设置面板里
/// 列着,**而新屏幕一处都没接** —— 拨了没有任何反应。底层那份实现是
/// 好的(`capabilities::notify`),只是除了 headless 没人调。
///
/// 发在宿主而不是屏幕上:弹窗和铃声是操作系统的事,而屏幕碰不到操作
/// 系统。这也顺手给 daemon / ACP 那几个走同一个宿主的入口带上了。
fn notify_turn(
    control: &RuntimeControl,
    working_dir: &std::path::Path,
    completion: &atomcode_coding::TurnCompletion,
) {
    use atomcode_capabilities::notify;
    let Some(source) = control.host_config.as_ref() else {
        return;
    };
    let cfg = source.notifications();
    if !would_notify(&cfg) {
        return;
    }
    let (reason, stats) = match completion {
        atomcode_coding::TurnCompletion::Completed { reason, stats, .. } => {
            (notify_stop_reason(*reason), stats)
        }
        atomcode_coding::TurnCompletion::SnapshotUnavailable { stats, .. } => {
            (notify::NotifyStopReason::Error, stats)
        }
    };
    notify::notify_turn_finished(
        &cfg,
        notify::TurnNotification {
            duration: stats.duration,
            turn_count: stats.turn_count,
            tool_call_count: stats.tool_call_count,
            total_tokens: Some(stats.prompt_tokens + stats.completion_tokens),
            stop_reason: reason,
            working_dir: Some(working_dir),
        },
    );
}

/// 有一件事在等人拿主意。
///
/// 和回合结束同一条路,同一批开关:这也是“活停在这儿了”,而且更坏 ——
/// 回合结束至少是结束了,这一件是在等,没人回来就一直等。
fn notify_waiting(
    control: &RuntimeControl,
    working_dir: &std::path::Path,
    request: &atomcode_coding::RuntimeRequest,
) {
    use atomcode_capabilities::notify;
    let Some(source) = control.host_config.as_ref() else {
        return;
    };
    let cfg = source.notifications();
    if !would_notify(&cfg) {
        return;
    }
    notify::notify(
        &cfg,
        notify::NotificationEvent::ApprovalNeeded(notify::ApprovalNotification {
            tool_name: &request.kind,
            detail: None,
            working_dir: Some(working_dir),
        }),
    );
}

/// 一个目标结束时要不要说、说哪一种:`Some(true)` 达成,`Some(false)` 停了但判不了
/// 算不算达成,`None` 不用这里说。说什么、什么颜色由屏幕决定(`HostEvent::GoalEnded`)。
///
/// 只管两种终态:**达成**和**停了但判不了算不算达成**。徒有徽标消失
/// 的话,这两种在屏上一模一样 —— 而第二种会被当成第一种,人以为目标
/// 完成了。另外几种(停死、评估失败、发不出下一轮)是暂停,原因在目标状态里,
/// 在这儿再说一遍就是说两遍。
///
/// `Cancelled` 也不说:那是人自己停的,命令已经答过一句了。
fn goal_ending(progress: &atomcode_coding::GoalProgress) -> Option<bool> {
    use atomcode_coding::GoalTerminal;
    match progress.terminal? {
        GoalTerminal::Met => Some(true),
        // 停下来了、运行时又没给出原因 —— 这正是「评估没有结论」那一种。
        GoalTerminal::Stopped if progress.last_reason.is_none() => Some(false),
        _ => None,
    }
}

/// 一句给人看的话,走屏幕画警告的那条路。
///
/// `AgentEvent::Error` 画成红色(`tui/src/plugin.rs` 的 `say_refused`):没做成的事
/// 走这条;只是要让人知道的走 `AgentEvent::Hint`,`ControllerWarning` 就是。
fn said(message: std::borrow::Cow<'_, str>) -> AgentEvent {
    AgentEvent::Error {
        message: message.into_owned(),
        http_status: None,
        code: None,
        retryable: None,
        // 一句"给人看的话"(识图失败、压缩被打断…):它不是回合的收尾错误。
        retry_after_secs: None,
        ends_turn: false,
    }
}

/// Why the runtime refused a handle-protocol command, in that protocol's words.
fn command_error(error: RuntimeError) -> CommandError {
    match error {
        RuntimeError::CancellationPending => CommandError::Busy {
            reason: tr(SMsg::RuntimeCancellationPending).into_owned(),
        },
        RuntimeError::Busy => CommandError::Busy {
            reason: tr(SMsg::RuntimeBusy).into_owned(),
        },
        RuntimeError::BackgroundJobsRunning { .. } => CommandError::Busy {
            reason: error.to_string(),
        },
        RuntimeError::StaleRequest { .. } => CommandError::StaleQuestion,
        _ => CommandError::Unavailable,
    }
}

fn queue_event(
    session: String,
    items: Vec<atomcode_coding::QueuedPreview>,
    removed: Vec<String>,
) -> HostEvent {
    HostEvent::QueueChanged {
        session,
        removed,
        items: items
            .into_iter()
            .map(|item| atomcode_host_api::QueuedMessage {
                receipt: item.receipt,
                text: item.text,
                images: item.images,
                recovered: item.recovered,
            })
            .collect(),
    }
}

/// Host control over a runtime.
pub struct RuntimeControl {
    handle: CodingRuntimeHandle,
    /// The live session, as the runtime last said. Empty for a runtime with none.
    session: Mutex<String>,
    /// What the runtime runs, for a change that is expressed as a new
    /// configuration — the thinking level.
    config: Mutex<CodingAgentConfig>,
    /// The host configuration this graph was built from, by
    /// [`HostConfig::fingerprint`]. `None` for a host that has no configuration
    /// source or cannot say.
    fingerprint: Mutex<Option<String>>,
    watchers: Mutex<Vec<mpsc::UnboundedSender<HostEvent>>>,
    front_end: Arc<FrontEnd>,
    /// How this host resolves configuration, when it can.
    ///
    /// Held here rather than stashed on the front end and read back: the front
    /// end was carrying it for this adapter's benefit, which is what kept a
    /// Product crate holding a front-end contract's type.
    host_config: Option<Arc<dyn HostConfig>>,
    /// Why no provider can serve, once it has been said — by the runtime's
    /// event or by the answer to `Readiness`, whichever reached the screen
    /// first. A runtime that starts without a provider says so on both at the
    /// same moment, and the person read the same sentence twice. Cleared when a
    /// provider serves again, so losing it later is said again.
    unavailable_said: Mutex<Option<ProviderUnavailableReason>>,
    /// What this adapter asks the process for — sharing, the browser setup
    /// command, the language switch, catalog resume. Handed in by the host that
    /// connects the runtime, so one adapter serves a terminal and a daemon.
    services: Arc<dyn HostServices>,
}

impl RuntimeControl {
    fn reasoning_persistence_reply(
        &self,
        saved: Result<Option<ConfigFingerprintChange>, String>,
    ) -> HostReply {
        match saved {
            Ok(change) => {
                if let Some(change) = change {
                    let mut applied = self.fingerprint.lock().expect("fingerprint poisoned");
                    // An intervening external edit still needs a full reload.
                    if applied.as_ref() == Some(&change.before) {
                        *applied = Some(change.after);
                    }
                }
                HostReply::Done
            }
            Err(error) => HostReply::DoneWithNote {
                note: tr(SMsg::ReasoningNotKept { error: &error }).into_owned(),
            },
        }
    }

    /// Whether `reason` still has to be said: `false` when it is already what
    /// the screen was told and nothing has served since.
    fn tell_unavailable(&self, reason: ProviderUnavailableReason) -> bool {
        let mut said = self
            .unavailable_said
            .lock()
            .expect("unavailable_said poisoned");
        if *said == Some(reason) {
            return false;
        }
        *said = Some(reason);
        true
    }

    fn provider_serves(&self) {
        *self
            .unavailable_said
            .lock()
            .expect("unavailable_said poisoned") = None;
    }

    /// Tell every subscriber what its agent is, again, without touching the log.
    ///
    /// For a change that alters what a row *says* rather than what happened —
    /// the language, a provider, the thinking level. It moves no fact, so the
    /// front end hears `Described` once more instead of waiting for its next
    /// subscribe to notice.
    pub fn redescribe(&self) {
        if let Some(app) = self.front_end.app() {
            self.front_end.feed().redescribe(&app);
        }
    }
    /// The runtime this controls — for a host holding several
    /// (`crate::background`), which cancels and stops them itself.
    pub fn runtime(&self) -> &CodingRuntimeHandle {
        &self.handle
    }

    /// The mode a replacement session may inherit from this one.
    pub async fn mode_for_new_session(&self) -> Result<atomcode_host_api::Mode, HostError> {
        self.handle
            .mode_for_new_session()
            .await
            .map(host_mode)
            .map_err(refused)
    }

    /// Replay the latest queue to a screen that joined late or returned from
    /// another foreground slot. Do not replay a previous deletion.
    pub fn queue_snapshot(&self) -> Option<HostEvent> {
        let view = self.handle.live_view().ok()?;
        let items = view.events.into_iter().rev().find_map(|e| match e.event {
            CodingRuntimeEvent::QueueChanged { items, .. } => Some(items),
            _ => None,
        })?;
        (!items.is_empty()).then(|| queue_event(view.session_id, items, Vec::new()))
    }

    /// The live session, as the runtime last said.
    pub fn session_id(&self) -> String {
        self.session.lock().expect("session poisoned").clone()
    }

    /// Where the runtime works now: `/cd` moves it, the configuration it was
    /// started with does not follow.
    pub async fn working_dir_now(&self) -> std::path::PathBuf {
        match self.handle.context_stats().await {
            Ok(stats) => stats.working_dir,
            Err(_) => self
                .config
                .lock()
                .expect("config poisoned")
                .working_dir
                .clone(),
        }
    }

    /// The front end this runtime's App feeds.
    pub fn front_end(&self) -> &Arc<FrontEnd> {
        &self.front_end
    }

    fn addressed(&self, session: &str) -> Result<(), HostError> {
        if *self.session.lock().expect("session poisoned") == session {
            Ok(())
        } else {
            Err(HostError::NotFound)
        }
    }

    /// Refuse a command based on a fact older than a message or a turn the
    /// session has had since (`docs/adr/0021` §9).
    ///
    /// The guard compares against the front end's own log, so it can only be
    /// applied to a front end that keeps one. Two different things look the
    /// same from here and must not be answered the same way:
    ///
    /// - **Not fed right now**, but it has been (`apps_fed() > 0`): the host is
    ///   between Apps. A caller's position cannot be checked, and letting the
    ///   command through would be assuming what this guard exists to verify.
    ///   Refused.
    /// - **Never fed at all**: this front end keeps no log — a protocol server
    ///   driving sessions with no screen, say. There is nothing for the caller
    ///   to be stale against, which is the same situation as a session this
    ///   feed has never seen, two lines below, and it is allowed for the same
    ///   reason. Refusing instead would mean such a front end could never undo
    ///   anything, which is what it did before this was distinguished.
    fn fresh(
        &self,
        session: &str,
        based_on: atomcode_kernel::session::SeqNo,
    ) -> Result<(), HostError> {
        let Some(app) = self.front_end.app() else {
            return without_a_log(self.front_end.apps_fed());
        };
        let Some(agent) = Feed::find(&app, session) else {
            return Ok(());
        };
        let events = agent.session().events();
        let moved = events.iter().any(|logged| {
            logged.seq > based_on
                && matches!(
                    logged.event,
                    atomcode_harness::session::SessionEvent::TurnStart { .. }
                        | atomcode_harness::session::SessionEvent::UserMessage { .. }
                )
        });
        if moved {
            return Err(HostError::Stale {
                current: events.last().map(|logged| logged.seq).unwrap_or(0),
            });
        }
        Ok(())
    }

    /// Put `next` in place of the configuration the runtime runs, and keep it.
    async fn reconfigure(&self, next: CodingAgentConfig) -> Result<HostReply, HostError> {
        self.handle
            .reassemble_provider(next.clone())
            .await
            .map_err(refused)?;
        *self.config.lock().expect("config poisoned") = next;
        Ok(HostReply::Done)
    }

    fn announce(&self, event: HostEvent) {
        self.watchers
            .lock()
            .expect("watchers poisoned")
            .retain(|watcher| watcher.send(event.clone()).is_ok());
    }

    /// Take a new live session the runtime reports, and say so.
    fn changed(&self, session: Option<String>) -> Result<HostReply, HostError> {
        let session = session.ok_or(HostError::Failed {
            message: "the runtime has no session to report".into(),
        })?;
        let previous = std::mem::replace(
            &mut *self.session.lock().expect("session poisoned"),
            session.clone(),
        );
        if previous != session {
            self.announce(HostEvent::SessionChanged {
                session: session.clone(),
                previous: (!previous.is_empty()).then_some(previous),
            });
        }
        Ok(HostReply::SessionChanged { session })
    }

    /// Throw a stored session away.
    ///
    /// **The lease is what refuses the live one**, and it is the only guard
    /// here that is worth having: a session being had — by this runtime or by
    /// another — is one whose lease cannot be acquired, so it comes back
    /// `SessionInUse` without this function knowing which runtime holds it. An
    /// explicit "is it mine?" check in front of it was written first and taken
    /// back out: removing it changed no answer (`a_stored_session_is_deleted_
    /// but_never_the_live_one` stayed green), which is the definition of code
    /// no criterion can see.
    ///
    /// Everything delegated from it goes with it: the store's own `delete`
    /// takes the children first, because nothing would ever offer those
    /// sessions again once the parent is gone.
    fn delete_stored(&self, session: &str) -> Result<(), HostError> {
        use atomcode_capabilities::session::SessionManager;
        // Which project's store it is in: sessions are kept per working
        // directory, and the one being deleted is usually not this session's.
        let scan = SessionManager::scan_all(&atomcode_coding::config::product_dirs_from_env());
        let entry = unique_stored_entry(&scan.entries, session)?;
        let dirs = atomcode_coding::config::product_dirs_from_env();
        let manager = SessionManager::with_root(
            SessionManager::sessions_root(&dirs).join(&entry.project_bucket),
        );
        // The lease is the other runtime's answer to "is anyone using this?":
        // one held elsewhere fails here rather than deleting under it.
        let lease = manager
            .acquire_lease(session)
            .map_err(|_| HostError::SessionInUse {
                id: session.to_string(),
            })?;
        manager.delete(&lease).map_err(|error| HostError::Failed {
            message: error.to_string(),
        })
    }

    async fn resume_stored(
        &self,
        session: String,
        target: String,
        across_projects: bool,
    ) -> Result<HostReply, HostError> {
        self.addressed(&session)?;
        if target == session {
            return Err(HostError::SessionInUse { id: target });
        }
        // Find the project once across the catalog. The importer revalidates
        // only that bucket before taking the lease.
        let scan = scan_session_catalog().await?;
        self.addressed(&session)?;
        let entry = find_switchable_entry(&scan.entries, &target)?;
        if entry.needs_newer_version {
            return Err(HostError::Failed {
                message: format!(
                    "session {target} was written by a newer AtomCode; update to resume it"
                ),
            });
        }
        // Resolve the runtime's current project before any fork or disk
        // mutation. A foreign lease cannot be mounted in this project;
        // adopting its bucket would also redirect future persistence.
        let here = self
            .handle
            .context_stats()
            .await
            .map_err(refused)?
            .working_dir;
        let working_dir = resume_working_dir(entry, here, across_projects)?;
        self.resume_catalog_entry(&session, entry, working_dir)
            .await
    }

    pub async fn resume_catalog_entry(
        &self,
        session: &str,
        entry: &CatalogEntry,
        working_dir: std::path::PathBuf,
    ) -> Result<HostReply, HostError> {
        self.addressed(session)?;
        if session == entry.id {
            return Err(HostError::SessionInUse {
                id: entry.id.clone(),
            });
        }
        // Interactive resume has the same busy-session semantics as
        // `atomcode-tuix`: the original runtime keeps its lease and we
        // continue from its last committed state in a native fork. The
        // prepared lease is handed straight to the runtime, so there is
        // no acquire/drop race between deciding and switching.
        let prepared = self
            .services
            .prepare_catalog_resume(&entry.project_bucket, &entry.id)
            .map_err(|error| HostError::Failed { message: error })?
            .ok_or(HostError::NotFound)?;
        let resumed_id = prepared.session_id.clone();
        let forked_from = prepared.forked_from;
        let copy = forked_from.as_ref().map(|_| prepared.lease.clone());
        let changed = match self
            .handle
            .resume_session_with_lease(resumed_id.clone(), working_dir, prepared.lease)
            .await
        {
            Ok(changed) => changed,
            Err(error) => {
                if let Some(copy) = copy {
                    atomcode_coding::runtime::discard_refused_copy(copy).await;
                }
                return Err(refused(error));
            }
        };
        let reply = self.changed(changed.session_id)?;
        match forked_from {
            Some(source_id) => Ok(HostReply::DoneWithNote {
                note: atomcode_config::i18n::t(atomcode_config::i18n::Msg::SessionBusyForked {
                    source_id: &source_id,
                    fork_id: &resumed_id,
                })
                .into_owned(),
            }),
            None => Ok(reply),
        }
    }

    fn list(working_dir: Option<String>) -> HostReply {
        use atomcode_capabilities::session::SessionManager;
        let scan = SessionManager::scan_all(&atomcode_coding::config::product_dirs_from_env());
        // 不按 fork 谱系折叠(`collapse_fork_lineages`,daemon 的目录调了它)。那条
        // 规矩只留谱系里最新的一条,而被藏起来的那条分叉**可能带着独有内容**:两个
        // runtime 同时接着一段对话跑(自动分叉的成因就是这个)时,两条都往前走了,
        // 藏掉哪条都是从选择器里再也选不回来。两行同名的麻烦是能读出来的,选不回来
        // 的会话是看不见的——选择器宁可多列一行。
        // Work done in the background for another conversation (a review) is
        // not offered: its result went back to that conversation.
        let dirs = atomcode_capabilities::session::WorkingDirs::of(&scan.entries);
        let all: Vec<(String, StoredSession)> = scan
            .entries
            .into_iter()
            .filter(|entry| entry.has_conversation() && !entry.delegated() && dirs.available(entry))
            .map(|entry| {
                (
                    entry.project_bucket,
                    StoredSession {
                        id: entry.id,
                        title: (!entry.name.is_empty()).then_some(entry.name),
                        working_dir: Some(entry.working_dir.display().to_string()),
                        created_at: u64::try_from(entry.created_at_ms).unwrap_or(0),
                        updated_at: u64::try_from(entry.updated_at_ms).unwrap_or(0),
                        turns: u32::try_from(entry.turn_count).unwrap_or(u32::MAX),
                        needs_newer_version: entry.needs_newer_version,
                        scheduled: entry.origin
                            == atomcode_capabilities::session::manager::SessionOrigin::Scheduled,
                        ..Default::default()
                    },
                )
            })
            .collect();
        let sessions_root =
            SessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
        let buckets: std::collections::HashMap<String, String> = all
            .iter()
            .map(|(bucket, session)| (session.id.clone(), bucket.clone()))
            .collect();
        let here_bucket = working_dir.as_deref().map(|dir| {
            SessionManager::project_hash(
                std::path::Path::new(dir),
                &atomcode_coding::config::product_dirs_from_env(),
            )
        });
        let hints = atomcode_host_api::SessionListHints {
            other_projects_have_history: here_bucket
                .as_ref()
                .is_some_and(|here| all.iter().any(|(bucket, _)| bucket != here)),
            scan_issue_path: scan
                .diagnostics
                .iter()
                .find(|issue| {
                    here_bucket.is_none()
                        || issue.project_bucket.is_none()
                        || issue.project_bucket == here_bucket
                })
                .map(|issue| {
                    let path = issue.path.to_string_lossy().replace(char::is_control, "�");
                    tracing::debug!(%path, kind = ?issue.kind, reason = %issue.message, "Resume session catalog scan issue");
                    path
                }),
        };
        let mut sessions = scope_sessions(all, working_dir.as_deref(), here_bucket.as_deref());
        // Only the rows the picker shows are probed: a lease and a log tail each.
        let probed = atomcode_capabilities::session::side_by_side(&sessions, |session| {
            let bucket = SessionManager::with_root(sessions_root.join(buckets.get(&session.id)?));
            let held = held_activity(&bucket, &session.id);
            // A scheduled run answers to its schedule, which runs it again.
            let interrupted = held.is_none()
                && !session.scheduled
                && matches!(bucket.interrupted_turn(&session.id), Ok(Some(_)));
            let unread = bucket.is_unread(&session.id);
            let title = heading(&bucket, &session.id, session.title.clone());
            Some((held, interrupted, unread, title))
        });
        for (session, probed) in sessions.iter_mut().zip(probed) {
            if let Some((held, interrupted, unread, title)) = probed {
                session.held = held;
                session.interrupted = interrupted;
                session.unread = unread;
                session.title = title;
            }
        }
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        HostReply::Sessions { sessions, hints }
    }
}

/// The name a picker row shows. A placeholder (`session-<id>`, `default`) is no
/// name: a session whose title was never generated — the side call off or
/// failed — showed its bare id here, while the reference picker and ACP already
/// read the first prompt in its place. Read the same way here, and only for a
/// placeholder, so a named session costs nothing.
fn heading(
    bucket: &atomcode_capabilities::session::SessionManager,
    id: &str,
    title: Option<String>,
) -> Option<String> {
    use atomcode_capabilities::session::SessionMeta;
    let placeholder = title
        .as_deref()
        .is_none_or(|t| t.trim().is_empty() || SessionMeta::name_needs_fallback(t, id));
    if !placeholder {
        return title;
    }
    bucket.first_prompt_preview(id).ok().flatten().or(title)
}

/// What another runtime holding `id` is doing with it. A failed probe leaves
/// the row unmarked: the mark is a hint, resuming still decides.
fn held_activity(
    bucket: &atomcode_capabilities::session::SessionManager,
    id: &str,
) -> Option<atomcode_host_api::HeldActivity> {
    use atomcode_capabilities::session::SessionActivity;
    use atomcode_host_api::HeldActivity;
    match bucket.activity(id) {
        Ok(Some(SessionActivity::Open)) => Some(HeldActivity::Open),
        Ok(Some(SessionActivity::Running)) => Some(HeldActivity::Running),
        Ok(Some(SessionActivity::Waiting)) => Some(HeldActivity::Waiting),
        Ok(None) => None,
        Err(error) => {
            tracing::debug!(session = id, %error, "session activity probe failed");
            None
        }
    }
}

/// Scope the picker by the same storage bucket used to acquire the resume lease.
/// A project marker preserves identity across directory renames. An empty project
/// stays empty; it must never silently expose or adopt another project's bucket.
fn scope_sessions(
    all: Vec<(String, StoredSession)>,
    working_dir: Option<&str>,
    here_bucket: Option<&str>,
) -> Vec<StoredSession> {
    all.into_iter()
        .filter(|(bucket, session)| match here_bucket {
            Some(here) => bucket == here,
            None => working_dir.is_none() || session.working_dir.as_deref() == working_dir,
        })
        .map(|(_, session)| session)
        .collect()
}

/// What this person has typed into this project before, newest first.
///
/// **Folded from the logs, never a second store.** What was typed is part of a
/// session's conversation, and a session's conversation is its event log
/// (`docs/adr/0024`). The other front end kept a file of its own beside them,
/// which is why undoing a turn there left the words in the history after the
/// conversation stopped having them — this cannot drift, because there is
/// nothing to drift from.
///
/// Scoped to the project, which is how sessions are stored anyway
/// (`sessions/<project_hash>`), and skipping the live session: the composer
/// already folds that one as it happens, and offering the same lines twice is
/// how a history stops being a list of distinct things.
///
/// **Undone turns are not offered.** A turn that was taken back is not
/// something this conversation said, and the arrow keys are how a person
/// re-sends something — re-sending a retracted instruction is the one outcome
/// worth ruling out.
/// What the person actually typed in a stored turn — the words, not a picture
/// the runtime recognised for a text-only model.
///
/// The message a text-only model reads has the VL caption folded into it
/// (`atomcode_i18n::product::split_vl_caption`), so a reader that wants the
/// person's half has to split it back out — the same thing the live recall does
/// in `Host::absorb`. Skipped here once, a resumed session seeded the up-arrow
/// history with the whole `[图片内容（由 …）]` wall, and an up-arrow dropped a
/// 997-char image description into the composer.
fn typed_words(user: &str) -> String {
    atomcode_i18n::product::split_vl_caption(user)
        .map(|(said, ..)| said)
        .unwrap_or_else(|| user.to_string())
}

fn typed_before(here: &std::path::Path, skip: &str, limit: usize) -> Vec<String> {
    use atomcode_capabilities::session::SessionManager;
    let manager =
        SessionManager::for_project(here, &atomcode_coding::config::product_dirs_from_env());
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out: Vec<String> = Vec::new();
    // Newest session first, so the most recent thing typed is the first thing
    // an up-arrow reaches.
    let mut sessions = manager.list_visible();
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    for meta in sessions {
        if out.len() >= limit {
            break;
        }
        if meta.id == skip {
            continue;
        }
        let Ok(history) = manager.read_history_text(&meta.id) else {
            continue;
        };
        for record in history.turns.into_iter().rev() {
            if out.len() >= limit {
                break;
            }
            let typed = typed_words(&record.user);
            let said = typed.trim();
            if said.is_empty() {
                continue;
            }
            if seen.insert(said.to_string()) {
                out.push(said.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod recall_tests {
    use super::typed_words;
    use atomcode_i18n::product::{t, Msg};

    /// An up-arrow through history recalls what the person typed, never the
    /// picture the runtime recognised for a text-only model.
    ///
    /// The bug this pins: a resumed session seeded recall from the stored
    /// message, which folds the VL caption in — so up-arrow dropped the whole
    /// `[图片内容（由 …）]` wall into the composer instead of `[Image #2] 这个呢?`.
    #[test]
    fn recall_keeps_the_words_not_the_folded_vl_caption() {
        let folded = t(Msg::VisionRecognised {
            model: "qwen-vl",
            text: "这是一张很长的图片描述，里面有大量逐字转录……",
        })
        .into_owned();

        // Words plus a picture: only the words come back.
        let msg = format!("[Image #2] 这个呢?\n\n{folded}");
        assert_eq!(typed_words(&msg), "[Image #2] 这个呢?");

        // An ordinary message is untouched.
        assert_eq!(typed_words("就是普通一句话"), "就是普通一句话");

        // A picture with no words: nothing to re-type, so recall skips it
        // (`typed_before` drops an empty line) rather than recalling the caption.
        let only = format!("\n\n{folded}");
        assert!(
            typed_words(&only).trim().is_empty(),
            "an image-only turn recalls no words, not the recognition: {:?}",
            typed_words(&only)
        );
    }
}

/// The last few exchanges of a stored session, for someone deciding whether to
/// come back to it.
///
/// Read from the log the session already keeps — the same door `/worklog` and
/// recall read it through — rather than by opening the session: looking at a
/// conversation must not start it.
///
/// **What a row cannot say is what it was about.** The list already gives the
/// name, the age and the turn count; the words are what tell a person whether
/// this is the one. Both halves of each exchange, oldest of the shown ones
/// first, so it reads the way the conversation ran.
///
/// Undone turns are left out: they were taken back, and a preview that shows
/// them describes a conversation that no longer exists.
fn preview_of(session: &str) -> Result<Vec<String>, HostError> {
    use atomcode_capabilities::session::SessionManager;
    /// How many exchanges. Enough to recognise a conversation, few enough to
    /// read at a glance while walking the list.
    const TURNS: usize = 3;
    /// One line each: a preview that wraps is a preview that hides the row
    /// under it.
    const WIDE: usize = 160;

    let scan = SessionManager::scan_all(&atomcode_coding::config::product_dirs_from_env());
    let entry = unique_stored_entry(&scan.entries, session)?;
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let manager =
        SessionManager::with_root(SessionManager::sessions_root(&dirs).join(&entry.project_bucket));
    let history = manager
        .read_history_text(session)
        .map_err(|error| HostError::Failed {
            message: error.to_string(),
        })?;
    // Which model this conversation was with — the first thing a person checks
    // when deciding whether to go back to it.
    //
    // **The model, not "provider - model"** as the other front end showed: the
    // provider is not a fact anywhere. `RequestHeader` carries the model, the
    // session index carries neither, so a provider here would have to be
    // guessed from the model's name. Saying the half that is recorded beats
    // inventing the half that is not.
    //
    // The LAST header, because a session that switched models ended on the one
    // it would resume from.
    let kept: Vec<_> = history.turns.iter().rev().take(TURNS).collect();
    let mut lines = Vec::new();
    if let Some(model) = &history.model {
        lines.push(
            atomcode_i18n::product::t(atomcode_i18n::product::Msg::PreviewModel { model })
                .into_owned(),
        );
    }
    for record in kept.into_iter().rev() {
        for (who, text) in [
            (atomcode_i18n::product::Msg::PreviewSaid, &record.user),
            (
                atomcode_i18n::product::Msg::PreviewAnswered,
                &record.assistant,
            ),
        ] {
            let first = text.lines().find(|line| !line.trim().is_empty());
            let Some(first) = first else {
                continue;
            };
            let said: String = first.trim().chars().take(WIDE).collect();
            lines.push(format!("{}{said}", atomcode_i18n::product::t(who)));
        }
    }
    Ok(lines)
}

/// The runtime's loaded asset sources, alongside local configuration/memory paths.
/// Instruction and skill status comes from mounted services. Disk inspection may
/// mark changes but never replaces the loaded source with a new candidate.
fn source_groups(
    working_dir: &std::path::Path,
    assets: &atomcode_coding::runtime::RuntimeAssetSources,
    dirs: &atomcode_capabilities::ProductDirs,
) -> Vec<atomcode_host_api::SourceGroup> {
    use atomcode_capabilities::instructions::InstructionState;
    use atomcode_capabilities::memory::MemoryStore;
    use atomcode_host_api::{SourceFile, SourceGroup};

    let file = |label: &str, path: std::path::PathBuf| SourceFile {
        label: label.to_string(),
        present: path.is_file(),
        detail: None,
        path: path.display().to_string(),
    };
    let mut groups = vec![
        SourceGroup {
            summary: None,
            label: tr(SMsg::SourceConfigFile).into_owned(),
            files: vec![file(
                &tr(SMsg::SourceSettings),
                atomcode_config::config::Config::default_path(),
            )],
        },
        SourceGroup {
            summary: None,
            label: tr(SMsg::SourceInstructionFiles).into_owned(),
            files: assets
                .instructions
                .iter()
                .filter(|source| {
                    source.state != InstructionState::Missing
                        || source.disk_changed
                        || source.scope != "PROJECT"
                        || source.path.file_name().is_some_and(|n| n == ".atomcode.md")
                            && !assets.instructions.iter().any(|s| {
                                s.scope == "PROJECT" && s.state != InstructionState::Missing
                            })
                })
                .map(|source| {
                    let scope = match source.scope {
                        "GLOBAL" => atomcode_config::i18n::t(
                            atomcode_config::i18n::Msg::StatusInstructionScopeGlobal,
                        ),
                        "USER" => atomcode_config::i18n::t(
                            atomcode_config::i18n::Msg::StatusInstructionScopeUser,
                        ),
                        _ => atomcode_config::i18n::t(
                            atomcode_config::i18n::Msg::StatusInstructionScopeProject,
                        ),
                    };
                    let state = match source.state {
                        InstructionState::Loaded => tr(SMsg::SourceLoaded),
                        InstructionState::Shadowed => tr(SMsg::SourceShadowed),
                        InstructionState::Empty => tr(SMsg::SourceEmpty),
                        InstructionState::Unreadable => tr(SMsg::SourceUnreadable),
                        InstructionState::Missing => tr(SMsg::SourceNotLoaded),
                    };
                    let changed = if source.disk_changed {
                        format!(" · {}", tr(SMsg::SourceDiskChanged))
                    } else {
                        String::new()
                    };
                    SourceFile {
                        label: scope.into_owned(),
                        path: source.path.display().to_string(),
                        // Loaded bytes remain available even after the file is removed.
                        present: source.state != InstructionState::Missing || source.disk_changed,
                        detail: Some(format!("{state}{changed}")),
                    }
                })
                .collect(),
        },
        SourceGroup {
            summary: None,
            label: tr(SMsg::SourceMemoryFiles).into_owned(),
            files: vec![
                file(
                    &atomcode_config::i18n::t(atomcode_config::i18n::Msg::StatusMemoryScopeGlobal),
                    MemoryStore::global(dirs.user()).path().to_path_buf(),
                ),
                file(
                    &atomcode_config::i18n::t(atomcode_config::i18n::Msg::StatusMemoryScopeProject),
                    MemoryStore::project(&dirs.project(working_dir))
                        .path()
                        .to_path_buf(),
                ),
                file(
                    &atomcode_config::i18n::t(atomcode_config::i18n::Msg::StatusMemoryScopeLocal),
                    MemoryStore::local(&dirs.project(working_dir))
                        .path()
                        .to_path_buf(),
                ),
            ],
        },
    ];
    if !assets.skill_dirs.is_empty()
        || !assets.skills.is_empty()
        || !assets.skill_diagnostics.is_empty()
    {
        let mut files: Vec<_> = assets
            .skill_dirs
            .iter()
            .map(|path| SourceFile {
                label: tr(SMsg::SourceSkillDirs).into_owned(),
                path: path.display().to_string(),
                present: path.is_dir(),
                detail: None,
            })
            .collect();
        files.extend(assets.skills.iter().map(|(name, path)| SourceFile {
            label: name.clone(),
            path: path.display().to_string(),
            present: true,
            detail: Some(tr(SMsg::SourceLoaded).into_owned()),
        }));
        files.extend(assets.skill_diagnostics.iter().map(|d| SourceFile {
            label: tr(SMsg::SourceSkillDiagnostics).into_owned(),
            path: d.path.display().to_string(),
            present: true,
            detail: Some(d.reason.clone()),
        }));
        let failed = assets
            .skill_diagnostics
            .iter()
            .filter(|d| d.warning)
            .count();
        groups.push(SourceGroup {
            label: "Skills".into(),
            summary: Some(
                tr(SMsg::SourceSkillSummary {
                    loaded: assets.skills.len(),
                    directories: assets.skill_dirs.len(),
                    overridden: assets.skill_diagnostics.len() - failed,
                    failed,
                })
                .into_owned(),
            ),
            files,
        });
    }
    groups
}

/// One page of `events` for a screen, and what the facts before it amount to.
fn display_history(
    id: &str,
    events: &[atomcode_kernel::session::LoggedEvent],
    cursor: Option<&atomcode_kernel::session::history::Cursor>,
    turns: usize,
) -> Result<
    (
        atomcode_kernel::session::history::Page,
        Vec<atomcode_kernel::session::Committed>,
    ),
    String,
> {
    use atomcode_kernel::session::history;
    let source = if cursor.is_none() {
        history::bootstrap_events(events)
    } else {
        events
    };
    let (range, page) = history::range(id, source, cursor, turns)
        .map_err(|e| format!("History cursor refused: {e:?}"))?;
    let seed = atomcode_capabilities::session::history_seed::state_seed(id, &events[..range.start]);
    Ok((page, seed))
}

async fn session_disk<T: Send + 'static>(
    read: impl FnOnce() -> Result<T, HostError> + Send + 'static,
) -> Result<T, HostError> {
    tokio::task::spawn_blocking(read)
        .await
        .map_err(|error| HostError::Failed {
            message: error.to_string(),
        })?
}

pub async fn scan_session_catalog() -> Result<CatalogScan, HostError> {
    let dirs = atomcode_coding::config::product_dirs_from_env();
    session_disk(move || Ok(SessionManager::scan_all(&dirs))).await
}

#[async_trait]
impl HostControl for RuntimeControl {
    async fn call(&self, command: HostCommand) -> Result<HostReply, HostError> {
        match command {
            HostCommand::NewSession { session } => {
                self.addressed(&session)?;
                let changed = self.handle.fresh_session().await.map_err(refused)?;
                self.changed(changed.session_id)
            }
            HostCommand::ForkSession { session } => {
                self.addressed(&session)?;
                let changed = self.handle.fork_session(&session).await.map_err(refused)?;
                let id = changed.session_id.clone().ok_or(HostError::Unavailable)?;
                self.changed(changed.session_id)?;
                Ok(HostReply::DoneWithNote {
                    note: tr(SMsg::SessionForked {
                        source: &session,
                        id: &id,
                    })
                    .into_owned(),
                })
            }
            HostCommand::Resume { session, target } => {
                self.resume_stored(session, target, false).await
            }
            HostCommand::ResumeAcrossProjects { session, target } => {
                self.resume_stored(session, target, true).await
            }
            HostCommand::SetReasoningEffort { session, level } => {
                let _update = atomcode_coding::runtime::lock_model_selection_update().await;
                self.addressed(&session)?;
                let mut next = self.handle.configuration().await.map_err(refused)?;
                next.chat_options.reasoning_effort = level;
                self.handle
                    .update_reasoning_effort(next.clone())
                    .await
                    .map_err(refused)?;
                let selection = next.provider_name.clone();
                *self.config.lock().expect("config poisoned") = next;
                Ok(self.reasoning_persistence_reply(
                    self.host_config.as_ref().map_or(Ok(None), |source| {
                        source.set_reasoning_effort(&selection, level)
                    }),
                ))
            }
            HostCommand::Sources { session } => {
                self.addressed(&session)?;
                // The runtime's own working directory, not the process's: a
                // session that has been `cd`-ed reads a different project's
                // files, and the page is about the session.
                let now = self
                    .handle
                    .context_stats_with(true)
                    .await
                    .map_err(refused)?;
                Ok(HostReply::Sources {
                    groups: source_groups(
                        &now.working_dir,
                        &now.assets.unwrap_or_default(),
                        &atomcode_coding::config::product_dirs_from_env(),
                    ),
                })
            }
            HostCommand::ListSessions { working_dir } => {
                session_disk(move || Ok(Self::list(working_dir))).await
            }
            HostCommand::ListTaskSessions { session } => {
                self.addressed(&session)?;
                let here = self
                    .handle
                    .context_stats()
                    .await
                    .map_err(refused)?
                    .working_dir;
                let parent = session.clone();
                let sessions = session_disk(move || {
                    let dirs = atomcode_coding::config::product_dirs_from_env();
                    let manager = SessionManager::for_project(&here, &dirs);
                    Ok(manager
                        .children(&parent)
                        .into_iter()
                        .filter_map(|meta| manager.read_event_header(&meta.id).ok())
                        .filter_map(|header| {
                            atomcode_host_api::TaskSession::from_header(header, &parent)
                        })
                        .collect())
                })
                .await?;
                self.addressed(&session)?;
                Ok(HostReply::TaskSessions { sessions })
            }
            HostCommand::DeleteSession { session } => {
                self.delete_stored(&session)?;
                Ok(HostReply::Done)
            }
            HostCommand::DisplayHistory {
                session,
                cursor,
                turns,
            } => {
                self.addressed(&session)?;
                let here = self
                    .handle
                    .context_stats()
                    .await
                    .map_err(refused)?
                    .working_dir;
                // The live agent holds the facts its log does, and is what the
                // subscription after this page replays from. Without one, disk
                // reads see committed native facts under the runtime's lease;
                // the runtime remains the only writer and lifecycle owner.
                let live = self
                    .front_end
                    .app()
                    .and_then(|app| Feed::find(&app, &session));
                let id = session.clone();
                let result = tokio::task::spawn_blocking(move || {
                    if let Some(agent) = live {
                        return agent.session().read_events(|events| {
                            display_history(&id, events, cursor.as_ref(), turns)
                        });
                    }
                    let dirs = atomcode_coding::config::product_dirs_from_env();
                    let manager =
                        atomcode_capabilities::session::SessionManager::for_project(&here, &dirs);
                    let events = if manager.is_event_session(&id) {
                        manager.load_events(&id).map_err(|e| e.to_string())?
                    } else if manager.list().iter().any(|m| m.id == id) {
                        return Err("Display paging requires a native event session".into());
                    } else {
                        Vec::new()
                    };
                    let shown = display_history(&id, &events, cursor.as_ref(), turns);
                    drop(events);
                    atomcode_capabilities::process_utils::return_freed_memory();
                    shown
                })
                .await
                .map_err(|e| HostError::Failed {
                    message: e.to_string(),
                })?
                .map_err(|message| HostError::Failed { message })?;
                self.addressed(&session)?;
                Ok(HostReply::DisplayHistory {
                    page: result.0,
                    seed: result.1,
                })
            }
            HostCommand::PreviewSession { session } => {
                session_disk(move || {
                    Ok(HostReply::SessionPreview {
                        lines: preview_of(&session)?,
                    })
                })
                .await
            }
            HostCommand::History { session, limit } => {
                self.addressed(&session)?;
                // Where this session works, from the runtime rather than from
                // the process: the sessions of a project are stored under it,
                // and `/cd` moves it.
                let here = self
                    .handle
                    .context_stats()
                    .await
                    .map_err(refused)?
                    .working_dir;
                let id = session.clone();
                let entries =
                    session_disk(move || Ok(typed_before(&here, &id, limit as usize))).await?;
                self.addressed(&session)?;
                Ok(HostReply::History { entries })
            }
            HostCommand::Undo {
                session,
                turn,
                based_on,
            } => {
                self.addressed(&session)?;
                self.fresh(&session, based_on)?;
                let undone = match turn {
                    None => self.handle.undo_to_prompt(None).await.map_err(refused),
                    // A point names a turn of the log, and is undone as one: not
                    // as its prompt ordinal, which a compaction since has made
                    // point past the end of the folded conversation.
                    // Conversation undo is owned by the native log. A turn
                    // cancelled before its first request may have no workspace
                    // checkpoint, but its accepted prompt is still undoable.
                    Some(turn) => {
                        self.handle
                            .undo_to_turn(turn)
                            .await
                            .map_err(|error| match error {
                                atomcode_coding::RuntimeError::RewindPointUnavailable {
                                    turn_id,
                                } => HostError::RewindPointNotFound { turn: turn_id },
                                other => refused(other),
                            })
                    }
                }?;
                Ok(HostReply::Undone {
                    prompt: Some(undone.restored_prompt),
                    restored_files: Vec::new(),
                })
            }
            HostCommand::RewindPoints { session } => {
                self.addressed(&session)?;
                let catalog = self.handle.rewind_points().await.map_err(refused)?;
                Ok(HostReply::RewindPoints {
                    points: catalog
                        .points
                        .into_iter()
                        .rev()
                        .map(|point| atomcode_host_api::RewindPoint {
                            turn: point.turn_id,
                            prompt: point.prompt_preview,
                            file_totals: point.file_totals.map(|t| {
                                atomcode_host_api::RewindTotals {
                                    count: t.count,
                                    additions: t.additions,
                                    deletions: t.deletions,
                                    binary: t.binary,
                                }
                            }),
                            changes: point
                                .files
                                .into_iter()
                                .map(|file| atomcode_host_api::ChangedFile {
                                    path: file.path,
                                    added: file.additions,
                                    removed: file.deletions,
                                    binary: file.binary,
                                    // A rewind point compares two trees; there
                                    // is no index in that question to ask.
                                    change: None,
                                    staged: false,
                                })
                                .collect(),
                            code: point.before_tree.is_some(),
                            undone: catalog.undone.contains(&point.turn_id),
                        })
                        .collect(),
                    code_unavailable: catalog.code_unavailable.map(|why| {
                        use atomcode_coding::runtime::CodeUnavailable as Why;
                        match why {
                            Why::NotEnabled => atomcode_host_api::CodeUnavailable::NotEnabled,
                            Why::NoSession => atomcode_host_api::CodeUnavailable::NoSession,
                            Why::SetupFailed(message) => {
                                atomcode_host_api::CodeUnavailable::Failed { message }
                            }
                        }
                    }),
                })
            }
            HostCommand::Rewind {
                session,
                turn,
                scope,
                based_on,
                agreed,
            } => {
                self.addressed(&session)?;
                self.fresh(&session, based_on)?;
                let scope = match scope {
                    atomcode_kernel::session::RewindScope::Conversation => {
                        atomcode_coding::runtime::RewindScope::Conversation
                    }
                    atomcode_kernel::session::RewindScope::Code => {
                        atomcode_coding::runtime::RewindScope::Code
                    }
                    atomcode_kernel::session::RewindScope::Both => {
                        atomcode_coding::runtime::RewindScope::ConversationAndCode
                    }
                };
                let rewound = self
                    .handle
                    .rewind(turn, scope, agreed)
                    .await
                    .map_err(refused)?;
                Ok(HostReply::Undone {
                    prompt: rewound.restored_prompt,
                    restored_files: rewound.restored_files,
                })
            }
            HostCommand::SwitchModel { session, model } => {
                let _update = atomcode_coding::runtime::lock_model_selection_update().await;
                self.addressed(&session)?;
                let Some(source) = self.host_config.clone() else {
                    return Err(HostError::Failed {
                        message: "this host does not resolve models".into(),
                    });
                };
                let mut next = source
                    .for_model(&model)
                    .map_err(|message| HostError::Failed { message })?;
                // The thinking level is the session's, not the model's default.
                next.chat_options.reasoning_effort =
                    atomcode_kernel::provider::ReasoningEffort::from_config(
                        self.handle
                            .model_selection()
                            .await
                            .map_err(refused)?
                            .reasoning_effort
                            .as_deref(),
                    );
                let reply = self.reconfigure(next).await?;
                // Persist the selection so it survives the next start. Without
                // this the switch is runtime-only and the next launch resolves
                // the stale `default_model` from the file (the "reverts to the
                // old model on restart" bug). Best-effort: the live switch has
                // already taken effect, so a write failure must not fail it.
                if let Err(error) = source.set_default_model(&model) {
                    tracing::warn!(
                        target: "atomcode::model",
                        %model,
                        %error,
                        "model switched for this run but could not be persisted",
                    );
                    // **不能只进日志。** 日志写的是文件,而人看到的是一句
                    // 干干净净的「模型 → X」—— 于是重启之后又回到旧模型,
                    // 而没有任何一处说过它没存下。换本身确实成了,所以不能拒;
                    // 但也不能答一个干净的 `Done`。
                    return Ok(HostReply::DoneWithNote {
                        note: tr(SMsg::ModelNotKept {
                            error: &error.to_string(),
                        })
                        .into_owned(),
                    });
                }
                // The file now says what the session runs, so the fingerprint is
                // of the file as it is now — not the one read at start. Left at
                // the old one, a `/login` that writes the server default back
                // (the start's own bytes, often) reads as "unchanged" and its
                // reload keeps the session on the model it was switched to.
                // Taken only after the write landed: had it failed, the file
                // still says the old model, and an unrelated reload must not
                // pull the session back to it in the middle of the run.
                *self.fingerprint.lock().expect("fingerprint poisoned") = source.fingerprint();
                Ok(reply)
            }
            HostCommand::Browser { session, action } => {
                self.addressed(&session)?;
                let dirs = self.config.lock().expect("config poisoned").dirs.clone();
                let note = self.services.browser(&dirs, action).await?;
                Ok(HostReply::DoneWithNote { note })
            }
            HostCommand::McpStatus { session } => {
                self.addressed(&session)?;
                use atomcode_capabilities::mcp::ServerStatus;
                use atomcode_host_api::{McpServer, McpServerState};
                let status = self.handle.mcp_status().await.map_err(refused)?;
                Ok(HostReply::McpServers {
                    servers: status
                        .servers
                        .into_iter()
                        .map(|(name, state)| McpServer {
                            name,
                            state: match state {
                                ServerStatus::Connecting => McpServerState::Connecting,
                                ServerStatus::Connected => McpServerState::Connected,
                                ServerStatus::BlockedUntrusted => McpServerState::Untrusted,
                                ServerStatus::Failed(message) => McpServerState::Failed { message },
                                ServerStatus::Disconnected => McpServerState::Disconnected,
                            },
                        })
                        .collect(),
                })
            }
            // The panel's list: every configured server, disabled ones included,
            // with the live status and this session's tool counts. `McpStatus`
            // answers a different question — it reports only what the running
            // session actually has, so a server that is switched off is not in
            // it at all.
            HostCommand::McpManage { session } => {
                self.addressed(&session)?;
                let rows = self.handle.mcp_rows().await.map_err(refused)?;
                Ok(HostReply::McpRows {
                    paused: rows.paused,
                    rows: rows.rows.into_iter().map(to_mcp_row).collect(),
                })
            }
            // One configured server in full, for the detail page. An unknown key
            // is `NotFound`, not an empty page: the name is what the person asked
            // about, and `McpManage` is where the real names are.
            HostCommand::McpDetail { session, server } => {
                self.addressed(&session)?;
                let snapshot = self.handle.mcp_detail(server).await.map_err(refused)?;
                snapshot
                    .detail
                    .map(|facts| HostReply::McpDetail {
                        detail: to_mcp_detail(facts),
                    })
                    .ok_or(HostError::NotFound)
            }
            // One thing to one configured server. The answer is the refreshed
            // list rather than a bare success — what happened, not what was asked
            // for — and it is the same `mcp_rows()` the read path uses, so the
            // page and the action cannot disagree about the server it changed.
            HostCommand::McpAct {
                session,
                server,
                action,
            } => {
                self.addressed(&session)?;
                // A `#[non_exhaustive]` action this build cannot name is refused
                // rather than rounded to a neighbour: the call below writes into
                // the person's file.
                let action = to_mcp_action(action).ok_or_else(|| HostError::Failed {
                    message: "this build does not know that MCP action".into(),
                })?;
                if matches!(
                    action,
                    atomcode_coding::parts::McpAction::PauseAll
                        | atomcode_coding::parts::McpAction::ResumeAll
                ) {
                    self.handle
                        .set_mcp_paused(
                            session,
                            action == atomcode_coding::parts::McpAction::PauseAll,
                        )
                        .await
                        .map_err(refused)?;
                } else {
                    self.handle.mcp_act(server, action).await.map_err(refused)?;
                }
                let rows = self.handle.mcp_rows().await.map_err(refused)?;
                Ok(HostReply::McpRows {
                    paused: rows.paused,
                    rows: rows.rows.into_iter().map(to_mcp_row).collect(),
                })
            }
            HostCommand::Settings { session } => {
                self.addressed(&session)?;
                Ok(HostReply::Settings {
                    settings: self
                        .host_config
                        .clone()
                        .map(|source| source.settings())
                        .unwrap_or_default(),
                })
            }
            // Written to the host's file. Whether it takes effect now or at the
            // next start is the setting's own business — said in the listing, so
            // a person knows before they change it.
            //
            // `language` is the one that has to take effect here: it is declared
            // `ImmediateUi`, and what "immediately" means for it is the process's
            // locale table — the same table this screen's welcome block reads its
            // heading and tip descriptions from. Without this hop the file says
            // one language and everything drawn from the table keeps saying the
            // other until the next start, which is exactly what the setting's own
            // `applies` field promises does not happen.
            HostCommand::SetSetting { session, id, value } => {
                self.addressed(&session)?;
                let source = self.host_config.clone().ok_or_else(|| HostError::Failed {
                    message: tr(SMsg::HostNoEditableConfig).into_owned(),
                })?;
                source
                    .set_setting(&id, &value)
                    .map_err(|message| HostError::Failed { message })?;
                if id == "language" {
                    self.services.apply_language(&value);
                    // The screen's own table follows the locale on its next
                    // draw; the rows' glosses are in the description it
                    // already holds, so they have to be pushed again.
                    self.redescribe();
                }
                Ok(HostReply::Done)
            }
            HostCommand::ResetSetting { session, id } => {
                self.addressed(&session)?;
                let source = self.host_config.clone().ok_or_else(|| HostError::Failed {
                    message: tr(SMsg::HostNoEditableConfig).into_owned(),
                })?;
                source
                    .reset_setting(&id)
                    .map_err(|message| HostError::Failed { message })?;
                if id == "language" {
                    self.services.apply_language("auto");
                    self.redescribe();
                }
                Ok(HostReply::Done)
            }
            // The four a person means, onto the four this runtime has. `Ask` is
            // its `Build`: the names differ because the contract names what a
            // person chooses and the runtime names what it does.
            HostCommand::EnableAutoForProject { session } => {
                self.addressed(&session)?;
                self.handle
                    .select_mode(atomcode_coding::RuntimeMode::Auto)
                    .await
                    .map_err(refused)?;
                if let Ok(current) = self.handle.configuration().await {
                    *self.config.lock().expect("config poisoned") = current;
                }
                Ok(HostReply::Done)
            }
            HostCommand::SetMode { session, mode } => {
                self.addressed(&session)?;
                self.handle
                    .set_mode(runtime_mode(mode))
                    .await
                    .map_err(refused)?;
                if let Ok(current) = self.handle.configuration().await {
                    *self.config.lock().expect("config poisoned") = current;
                }
                Ok(HostReply::Done)
            }
            // Read back from the runtime, not from a copy this adapter keeps:
            // the mode that governs a tool call is the runtime's three flags, and
            // a second answer here could disagree with the one that refuses a
            // write. `Some` always — this host governs an execution mode, and
            // `None` is for a host whose tree carries none (see the contract).
            HostCommand::Mode { session } => {
                self.addressed(&session)?;
                let (mode, temporary_project_access) = self
                    .handle
                    .mode_with_project_access()
                    .await
                    .map_err(refused)?;
                Ok(HostReply::Mode {
                    mode: Some(host_mode(mode)),
                    temporary_project_access,
                })
            }
            // A new session, because what a conversation read and wrote belongs
            // to where it ran — the runtime says so by handing back a session
            // id, and the front end follows that stream instead.
            HostCommand::ChangeDirectory { session, directory } => {
                self.addressed(&session)?;
                let changed = self
                    .handle
                    .change_directory(std::path::PathBuf::from(directory))
                    .await
                    .map_err(refused)?;
                self.changed(changed.session_id)
            }
            HostCommand::McpTools { session, server } => {
                self.addressed(&session)?;
                let tools = self.handle.mcp_tools(server).await.map_err(refused)?;
                Ok(HostReply::McpTools { tools: tools.tools })
            }
            // Both are read off the conversation and handed back; nothing is
            // added to it.
            HostCommand::SideQuestion { session, question } => {
                self.addressed(&session)?;
                let answer = self
                    .handle
                    .side_question(session.clone(), question)
                    .await
                    .map_err(refused)?;
                self.addressed(&session)?;
                use atomcode_host_api::SideAnswer as Said;
                Ok(HostReply::SideAnswer {
                    answer: match answer {
                        SideAnswer::Answered(text) => Said::Answered { text },
                        SideAnswer::Failed { message } => Said::Failed { message },
                        SideAnswer::TimedOut => Said::TimedOut,
                        SideAnswer::Incomplete => Said::Incomplete,
                    },
                })
            }
            HostCommand::Recap { session } => {
                self.addressed(&session)?;
                let text = self.handle.recap().await.map_err(refused)?;
                Ok(HostReply::Recap { text })
            }
            // The catalog is the tree's, read through the runtime that owns it
            // — the screen may not reach into the agent's App
            // (`docs/adr/0022` §3).
            HostCommand::ToolCatalog { session } => {
                self.addressed(&session)?;
                let tools = self.handle.tool_catalog().await.map_err(refused)?;
                Ok(HostReply::ToolCatalog {
                    tools: tools.into_iter().map(catalog_tool).collect(),
                })
            }
            // Answers with the catalog as it now is, so a screen renders what
            // happened rather than what it asked for.
            HostCommand::SwitchTool {
                session,
                pattern,
                on,
            } => {
                self.addressed(&session)?;
                let tools = self
                    .handle
                    .switch_tool(pattern, on)
                    .await
                    .map_err(refused)?;
                Ok(HostReply::ToolCatalog {
                    tools: tools.into_iter().map(catalog_tool).collect(),
                })
            }
            HostCommand::WithdrawMcpTools { session } => {
                self.addressed(&session)?;
                self.handle.withdraw_mcp_tools().await.map_err(refused)?;
                Ok(HostReply::Done)
            }
            // The catalog is the tree's — the `models` seam the `/model` switch
            // already resolves through — read here rather than by the screen,
            // which may not reach into the agent's App (`docs/adr/0022` §3).
            // 这一会话自己花了多少,按模型分开。
            //
            // 读的是会话自己的记录(`aggregate_session_cost`),不是账号那一侧的
            // 额度 —— 所以跨账号、离线都答得出来。归因是 `SnapshotHook` 当时
            // 写下的:换过模型之后不会把旧的那些重新贴成新模型的。
            HostCommand::Cost { session } => {
                self.addressed(&session)?;
                use atomcode_capabilities::session::{aggregate_session_cost, SessionManager};
                let working_dir = self
                    .handle
                    .context_stats()
                    .await
                    .map_err(refused)?
                    .working_dir;
                self.addressed(&session)?;
                let dirs = atomcode_coding::config::product_dirs_from_env();
                let id = session.clone();
                let report = session_disk(move || {
                    SessionManager::for_project(&working_dir, &dirs)
                        .read_meta(&id)
                        .map(|meta| aggregate_session_cost(&meta))
                        .map_err(|error| HostError::Failed {
                            message: error.to_string(),
                        })
                })
                .await?;
                self.addressed(&session)?;
                // 账号名而不是选择 id:同一个账号下的好几个选择折成一个名字,
                // 而那是人认得出来的那个。目录里没有的(比如已经删掉的 provider)
                // 就原样用 id —— 编一个好听的名字比一串 id 更坏。
                let catalog = self
                    .host_config
                    .as_ref()
                    .map(|source| source.accounts())
                    .unwrap_or_default();
                Ok(HostReply::Cost {
                    models: report
                        .models
                        .into_iter()
                        .map(|item| atomcode_host_api::ModelCost {
                            account: catalog
                                .get(&item.provider_id)
                                .cloned()
                                .unwrap_or(item.provider_id),
                            model: item.model_id,
                            prompt: item.tokens.input + item.tokens.cached_input,
                            completion: item.tokens.output,
                            cached: item.tokens.cached_input,
                        })
                        .collect(),
                    unattributed: report.unattributed_tokens,
                })
            }
            HostCommand::Models { session } => {
                self.addressed(&session)?;
                use atomcode_host_api::ModelChoice;
                let app = self.front_end.app().ok_or(HostError::Unavailable)?;
                let models = app
                    .service::<atomcode_harness::seams::ModelsSvc>()
                    .ok_or_else(|| HostError::Failed {
                        message: tr(SMsg::HostNoModelCatalog).into_owned(),
                    })?;
                // The mounted catalog can outlive a provider swap. The runtime
                // owns the live selection, including mode-bound model changes.
                let current = self.handle.model_selection().await.map_err(refused)?.model;
                let current = (!current.is_empty()).then_some(current);
                Ok(HostReply::Models {
                    models: models
                        .list()
                        .into_iter()
                        .map(|model| ModelChoice {
                            // What tells two of them apart at a glance: whose
                            // account it is, and how much it can hold.
                            about: format!("{} · {}k", model.account, model.context_window / 1000),
                            id: model.id,
                        })
                        .collect(),
                    current,
                })
            }
            // A name is a fact in the log like everything else about the
            // session (`docs/adr/0024`): committed into the live one, so every
            // front end reading it hears the new name without being told twice.
            HostCommand::Rename { session, title } => {
                self.addressed(&session)?;
                let title = title.trim().to_string();
                if title.is_empty() {
                    return Err(HostError::Failed {
                        message: tr(SMsg::NameCannotBeEmpty).into_owned(),
                    });
                }
                let app = self.front_end.app().ok_or(HostError::Unavailable)?;
                let agent = app
                    .service::<atomcode_harness::seams::AgentsSvc>()
                    .and_then(|agents| agents.by_session(&session))
                    .ok_or(HostError::NotFound)?;
                let log = agent.session();
                let turn = log.current_turn();
                atomcode_harness::session::commit(
                    agent.ctx(),
                    &log,
                    // The person named it: `/rename` is an explicit choice, so the
                    // driver may pin it (a composer pill) as user-chosen.
                    atomcode_harness::session::SessionEvent::Titled {
                        turn,
                        title,
                        user_set: true,
                    },
                );
                Ok(HostReply::Done)
            }
            HostCommand::Retitle { session } => {
                self.addressed(&session)?;
                let app = self.front_end.app().ok_or(HostError::Unavailable)?;
                let agent = Feed::find(&app, &session).ok_or(HostError::NotFound)?;
                let namer = app
                    .service::<atomcode_harness::seams::SessionTitleSvc>()
                    .ok_or(HostError::Unavailable)?;
                let log = agent.session();
                let requested_at = log.last_seq();
                let result = namer.retitle(&log).await;
                // The same id may now belong to a replacement App after resume
                // or provider reload. Never publish into a detached session.
                let stale = || HostError::Failed {
                    message: tr(SMsg::RetitleStale).into_owned(),
                };
                self.addressed(&session).map_err(|_| stale())?;
                let current = self
                    .front_end
                    .app()
                    .and_then(|app| Feed::find(&app, &session));
                if !current.is_some_and(|live| Arc::ptr_eq(&live, &agent)) {
                    return Err(stale());
                }
                let title = result.ok_or_else(|| HostError::Failed {
                    message: tr(SMsg::RetitleFailed).into_owned(),
                })?;
                let note = tr_verbatim(SMsg::Retitled { title: &title }).into_owned();
                if !atomcode_harness::session::commit_generated_title(
                    agent.ctx(),
                    &log,
                    title,
                    atomcode_harness::session::TitleRequest::Retitle(requested_at),
                ) {
                    return Err(stale());
                }
                Ok(HostReply::DoneWithNote { note })
            }
            HostCommand::Reload { session } => {
                self.addressed(&session)?;
                // The configuration first: with it where it was, what follows is
                // a re-read of the disk beside it and the session stays in the
                // tree it is in. With it moved — or with a host that cannot say
                // — the graph is built again from it.
                if let Some(source) = self.host_config.clone() {
                    let now = source.fingerprint();
                    let before = self
                        .fingerprint
                        .lock()
                        .expect("fingerprint poisoned")
                        .clone();
                    if now.is_none() || now != before {
                        let next = source
                            .current()
                            .map_err(|message| HostError::Failed { message })?;
                        let changed = self
                            .handle
                            .reprepare_config(next.clone())
                            .await
                            .map_err(refused)?;
                        *self.config.lock().expect("config poisoned") = next;
                        *self.fingerprint.lock().expect("fingerprint poisoned") = now;
                        return match self.changed(changed.session_id)? {
                            HostReply::SessionChanged { session: now } if now == session => {
                                Ok(HostReply::Done)
                            }
                            other => Ok(other),
                        };
                    }
                }
                let changed = self.handle.reload_capabilities().await.map_err(refused)?;
                match self.changed(changed.session_id)? {
                    HostReply::SessionChanged { session: now } if now == session => {
                        Ok(HostReply::Done)
                    }
                    other => Ok(other),
                }
            }
            HostCommand::SignOut { session } => {
                self.addressed(&session)?;
                // Sharing first, and before the credentials: signing out is
                // "nobody is me any more", and a session still on the hub is
                // still readable from a phone or a browser by whoever has the
                // link. Deleting the credentials first would make "I logged
                // out" and "it is still on my phone" true at the same time —
                // and this step is the one that can fail.
                //
                // Best-effort by construction (`stop_all_sharing` never
                // errors): a relay child that will not die must not be able to
                // keep somebody logged in.
                self.services.stop_all_sharing();
                // Credentials, then the live provider — the same order
                // the classic screen's logout uses: a failure below must not
                // leave the identity file behind saying otherwise.
                atomcode_auth::logout(atomcode_coding::config::product_dirs_from_env().user())
                    .map_err(|error| HostError::Failed {
                        message: error.to_string(),
                    })?;
                self.handle
                    .deactivate_provider(ProviderUnavailableReason::SignedOut)
                    .await
                    .map_err(refused)?;
                Ok(HostReply::Done)
            }
            HostCommand::SignIn { session } => {
                self.addressed(&session)?;
                // A quota wait already owns a live foreground operation. Refresh
                // its allowance without rebuilding the agent or silently applying
                // changed permissions/models to the running task.
                if self.handle.refresh_quota_wait().await.map_err(refused)? {
                    return Ok(HostReply::DoneWithNote {
                        note: tr(SMsg::QuotaRefreshCheckingCurrentConfig).into_owned(),
                    });
                }
                let next = match self.host_config.clone() {
                    Some(source) => source
                        .after_sign_in()
                        .map_err(|message| HostError::Failed { message })?,
                    None => self.config.lock().expect("config poisoned").clone(),
                };
                // Login also refreshes account settings, permissions and tools.
                // Always apply them, even if the file's bytes did not change.
                let changed = self
                    .handle
                    .reprepare_config(next.clone())
                    .await
                    .map_err(refused)?;
                *self.config.lock().expect("config poisoned") = next;
                *self.fingerprint.lock().expect("fingerprint poisoned") = self
                    .host_config
                    .as_ref()
                    .and_then(|source| source.fingerprint());
                match self.changed(changed.session_id)? {
                    HostReply::SessionChanged { session: now } if now == session => {
                        Ok(HostReply::Done)
                    }
                    other => Ok(other),
                }
            }
            HostCommand::Autonomy { session } => {
                self.addressed(&session)?;
                let now = self.handle.autonomy().await.map_err(refused)?;
                // A goal wins when both are somehow registered: it is the one
                // with a condition to report, and a person who set a goal is
                // waiting on the goal.
                let running = now
                    .goal
                    .and_then(active_goal)
                    .or_else(|| now.looping.and_then(active_loop));
                Ok(HostReply::Autonomy { running })
            }
            HostCommand::Context { session, prompt } => {
                self.addressed(&session)?;
                let now = self
                    .handle
                    .context_stats_with(prompt)
                    .await
                    .map_err(refused)?;
                Ok(HostReply::Context {
                    window: now.context_window,
                    used: now.used_tokens,
                    model: now.model,
                    working_dir: now.working_dir.display().to_string(),
                    system_prompt: now.system_prompt,
                    persona: now.persona.map(|p| atomcode_host_api::PersonaInfo {
                        source: p.source,
                        appended: p.appended,
                        text: p.text,
                    }),
                })
            }
            // Best-effort by contract: a meter that is slow or down does not
            // make this fail, or `/usage` would be the one command that breaks
            // when the network hiccups. What it does do is SAY so
            // (`unavailable`): "there is no meter" and "I could not reach the
            // meter" both arrive as an empty list, and telling a person the
            // first when it was the second is telling them the opposite of the
            // truth — someone held back by the allowance would read "this host
            // does not count one".
            HostCommand::Usage {
                session,
                windows_only,
            } => {
                self.addressed(&session)?;
                let atomcode_coding::Allowance {
                    windows,
                    plan,
                    spent,
                    unavailable,
                    spent_unavailable,
                } = self.handle.usage(windows_only).await.map_err(refused)?;
                Ok(HostReply::Usage {
                    unavailable,
                    stats_unavailable: spent_unavailable,
                    plan: plan.map(|plan| atomcode_host_api::Entitlement {
                        plan: plan.plan,
                        active: plan.active,
                        claimed_at: plan.claimed_at,
                        expires_at: plan.expires_at,
                        remaining_days: plan.remaining_days,
                        total_days: plan.total_days,
                    }),
                    stats: spent.map(|spent| atomcode_host_api::UsageStats {
                        from: spent.from,
                        to: spent.to,
                        models: spent
                            .models
                            .into_iter()
                            .map(|m| atomcode_host_api::ModelUse {
                                name: m.name,
                                tokens: m.tokens,
                                requests: m.requests,
                            })
                            .collect(),
                        daily: spent
                            .daily
                            .into_iter()
                            .map(|d| atomcode_host_api::DayUse {
                                date: d.date,
                                tokens: d.tokens,
                                requests: d.requests,
                            })
                            .collect(),
                        series: spent
                            .series
                            .into_iter()
                            .map(|s| atomcode_host_api::ModelSeries {
                                name: s.name,
                                daily: s.daily,
                            })
                            .collect(),
                        total_tokens: spent.total_tokens,
                        total_requests: spent.total_requests,
                    }),
                    windows: windows
                        .into_iter()
                        .map(|w| atomcode_host_api::UsageWindow {
                            label: window_label(w.window_size_seconds, w.reset_label),
                            exhausted: w.quota_exhausted,
                            resets_at: w.reset_at_display,
                            resets_in_seconds: w.seconds_until_reset,
                            window_seconds: w.window_size_seconds.max(0),
                            // Whole percent, clamped: it is read off a bar.
                            used_percent: (w.usage_percent > 0.0)
                                .then(|| w.usage_percent.clamp(0.0, 100.0).round() as u8),
                            calls_used: (w.calls_used > 0).then_some(w.calls_used),
                            call_limit: (w.call_limit > 0).then_some(w.call_limit),
                        })
                        .collect(),
                })
            }
            HostCommand::Providers { session } => {
                self.addressed(&session)?;
                let providers = self
                    .host_config
                    .clone()
                    .map(|source| source.providers())
                    .unwrap_or_default();
                Ok(HostReply::Providers {
                    providers,
                    // What the running graph was built from, which is the one a
                    // person is on — not what the file calls the default, which
                    // a `/model` since then may have moved off.
                    current: Some(self.handle.configuration().await.map_err(refused)?.model),
                })
            }
            HostCommand::Hooks { session, args } => {
                self.addressed(&session)?;
                let here = self
                    .handle
                    .context_stats_with(false)
                    .await
                    .map_err(refused)?
                    .working_dir;
                let value = atomcode_capabilities::cc_hooks::inspection::command(
                    &here,
                    &atomcode_coding::config::product_dirs_from_env(),
                    &args,
                )
                .await
                .map_err(|message| HostError::Failed { message })?;
                Ok(HostReply::Hooks { value })
            }
            HostCommand::QueueDraft {
                session,
                receipt,
                discard,
            } => {
                self.addressed(&session)?;
                let action = if discard {
                    atomcode_coding::QueuedAction::Remove
                } else {
                    atomcode_coding::QueuedAction::Steer
                };
                if !self
                    .handle
                    .queued_action(receipt, action)
                    .await
                    .map_err(refused)?
                {
                    return Err(HostError::Cancelled);
                }
                Ok(HostReply::Done)
            }
            HostCommand::KeepQueue { session } => {
                self.addressed(&session)?;
                self.handle.keep_queue().await.map_err(refused)?;
                Ok(HostReply::Done)
            }
            HostCommand::Queue {
                session,
                receipt,
                text,
                images,
            } => {
                self.addressed(&session)?;
                let input = UserInput { text, images };
                let answer = self
                    .handle
                    .enqueue(receipt, input.clone())
                    .await
                    .map_err(refused)?;
                // With no turn to wait for it went out now, like any message.
                if matches!(answer, atomcode_coding::SubmitReceipt::Started { .. }) {
                    self.services.echo_local_input(&input);
                }
                Ok(HostReply::Done)
            }
            HostCommand::FollowUp { session, args } => {
                self.addressed(&session)?;
                let value = self
                    .handle
                    .follow_up(Some(session), args)
                    .await
                    .map_err(refused)?;
                Ok(HostReply::FollowUp { value })
            }
            HostCommand::TaskSpecs { session, args } => {
                self.addressed(&session)?;
                let value = self
                    .handle
                    .task_specs(session, args)
                    .await
                    .map_err(refused)?;
                Ok(HostReply::TaskSpecs { value })
            }
            HostCommand::ImportPatch { session, bytes } => {
                self.addressed(&session)?;
                let reference = self
                    .handle
                    .import_patch(session, bytes)
                    .await
                    .map_err(refused)?;
                Ok(HostReply::PatchImported { reference })
            }
            HostCommand::Changes {
                session,
                file,
                scope,
            } => {
                self.addressed(&session)?;
                let changes = self
                    .handle
                    .workspace_changes(file, workspace_scope(scope))
                    .await
                    .map_err(refused)?;
                // `states` runs parallel to `files` and is empty from a scope
                // that has none — `zip` on a short side would silently drop
                // every file, so it is indexed and defaulted instead.
                let states = changes.states;
                Ok(HostReply::Changes {
                    files: changes
                        .files
                        .into_iter()
                        .enumerate()
                        .map(|(at, f)| atomcode_host_api::ChangedFile {
                            path: f.path,
                            added: f.additions,
                            removed: f.deletions,
                            binary: f.binary,
                            change: states
                                .get(at)
                                .copied()
                                .flatten()
                                .map(|(status, _)| file_change(status)),
                            staged: states
                                .get(at)
                                .copied()
                                .flatten()
                                .is_some_and(|(_, staged)| staged),
                        })
                        .collect(),
                    diff: changes.diff,
                    unavailable: changes.unavailable,
                })
            }
            HostCommand::WhoAmI { session } => {
                self.addressed(&session)?;
                let identity = self
                    .host_config
                    .clone()
                    .and_then(|source| source.identity());
                Ok(match identity {
                    Some(Identity {
                        who,
                        detail,
                        stored_at,
                    }) => HostReply::Identity {
                        signed_in: true,
                        who: Some(who),
                        detail,
                        stored_at,
                    },
                    None => HostReply::Identity {
                        signed_in: false,
                        who: None,
                        detail: None,
                        stored_at: None,
                    },
                })
            }
            // Read as a setting, so a screen that can draw one setting can draw
            // this one, and `/config` and `/think` are looking at one value.
            HostCommand::Thinking { session } => {
                self.addressed(&session)?;
                let on = self
                    .handle
                    .configuration()
                    .await
                    .map_err(refused)?
                    .thinking_enabled
                    .unwrap_or(false);
                Ok(HostReply::Settings {
                    settings: vec![atomcode_host_api::Setting {
                        id: "thinking".into(),
                        label: tr(SMsg::SettingThinking).into_owned(),
                        value: if on { "on".into() } else { "off".into() },
                        accepts: "on | off".into(),
                        applies: atomcode_config::i18n::t(
                            atomcode_config::i18n::Msg::AppliesNextTurnCli,
                        )
                        .into_owned(),
                    }],
                })
            }
            // The provider is built with it, so this reassembles — the same
            // path the thinking *level* takes, for the same reason.
            HostCommand::SetThinking { session, on } => {
                self.addressed(&session)?;
                let mut next = self.handle.configuration().await.map_err(refused)?;
                next.thinking_enabled = Some(on);
                self.handle
                    .reassemble_provider(next.clone())
                    .await
                    .map_err(refused)?;
                let selection = next.provider_name.clone();
                *self.config.lock().expect("config poisoned") = next;
                Ok(self.reasoning_persistence_reply(
                    self.host_config.as_ref().map_or(Ok(None), |source| {
                        source.set_thinking_enabled(&selection, on)
                    }),
                ))
            }
            HostCommand::Readiness { session } => {
                self.addressed(&session)?;
                // Three checks the old driver protocol exposed separately and
                // the new bridge never carried over, asked once and answered
                // with what to do. Order matters: a stopped runtime cannot be
                // fixed by signing in, so it is reported first.
                if self.handle.is_stopped() {
                    return Ok(HostReply::Readiness {
                        ready: false,
                        why: Some(tr(SMsg::RuntimeAlreadyStopped).into_owned()),
                        fix: None,
                    });
                }
                let reason = self.handle.provider_unavailable_reason();
                // Always with its sentence: this is a question about now, and
                // the screen keeps the answer on its status row rather than
                // adding it to the conversation, so saying it again is not a
                // second line. It is recorded as said, so the runtime's own
                // event for the same reason does not add one either.
                if let Some(reason) = reason {
                    self.tell_unavailable(reason);
                }
                Ok(readiness_for(reason))
            }
            // The shell jobs the host holds, as the process table holds them.
            //
            // **Not the sessions above.** A background *session* is a
            // conversation out of view (`/bg`); a background *job* is a
            // command the agent started (`/work`). The table behind these is
            // the host's own — one process, one set of jobs — so it is not
            // filtered by session: a job a background session started is in
            // it too, and that is the truth rather than a guess about who
            // started what.
            //
            // The whole table, not only the running part: a job that has
            // ended and that nobody collected is still here, and each one
            // says which state it is in.
            //
            // The detail decodes a job's output tail, and the drop signals a
            // process tree — neither belongs on the runtime that is drawing the
            // screen. `session_disk` is the same `spawn_blocking` seam the disk
            // reads use.
            HostCommand::BackgroundJobs => {
                let jobs = session_disk(|| Ok(list_jobs())).await?;
                Ok(HostReply::BackgroundJobs {
                    // The list is an index: it carries no output. That is the
                    // contract, so it is made here rather than left to the
                    // store happening to leave the field empty.
                    jobs: jobs
                        .into_iter()
                        .map(|job| BackgroundJob {
                            output_tail: String::new(),
                            ..background_job(job)
                        })
                        .collect(),
                })
            }
            HostCommand::BackgroundJob { job_id } => {
                match session_disk(move || Ok(job_detail(&job_id))).await? {
                    Some(job) => Ok(HostReply::BackgroundJobDetail {
                        job: background_job(job),
                    }),
                    None => Err(HostError::NotFound),
                }
            }
            HostCommand::DropBackgroundJob { job_id } => match drop_job(&job_id).await {
                Some(outcome) => drop_reply(job_id, outcome),
                None => Err(HostError::NotFound),
            },
            _ => Err(HostError::Failed {
                message: tr(SMsg::RefusedUnsupported).into(),
            }),
        }
    }

    fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut watchers = self.watchers.lock().expect("watchers poisoned");
        // Opening the session can publish the recovered list before the
        // screen subscribes. Subscribe under the same lock as announcements.
        if let Some(event) = self.queue_snapshot() {
            let _ = tx.send(event);
        }
        watchers.push(tx);
        rx
    }
}

/// A usage window's name as the status row says it — "5h", "7d" — read off
/// the window's own length. The account service's `reset_label` is a sentence
/// ("当前窗口结束即重置额度（每 5 小时一个窗口）") meant for its own page; on a
/// one-line status row it crowds out everything else. The short units read the
/// same in every language. Only a window whose length the service did not
/// report falls back to the sentence.
fn window_label(size_seconds: i64, reset_label: String) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    match size_seconds {
        s if s <= 0 => reset_label,
        s if s % DAY == 0 => format!("{}d", s / DAY),
        s if s % HOUR == 0 => format!("{}h", s / HOUR),
        s if s % MINUTE == 0 => format!("{}m", s / MINUTE),
        _ => reset_label,
    }
}

/// The host's own job, in the contract's shape.
///
/// A translation, not a copy: the table behind it is the host's, and this
/// says the same facts in the words the front end draws. The state keeps its
/// meaning — `Exited { code }` is the shell's own code, `Killed` is "stopped",
/// and nothing here invents a third way a job can end.
fn background_job(job: JobInfo) -> BackgroundJob {
    BackgroundJob {
        job_id: job.job_id,
        command: job.command,
        state: match job.state {
            JobState::Running => BackgroundJobState::Running,
            JobState::Exited(code) => BackgroundJobState::Exited { code },
            JobState::Killed => BackgroundJobState::Killed,
        },
        started_at: job.started_at_ms,
        left_running: job.left_running,
        output_tail: job.output_tail,
    }
}

/// `docs/adr/0021` §8: what each runtime error is in the host contract.
/// A runtime refusal, as the contract says it.
///
/// A function rather than `impl From<RuntimeError> for HostError`: both types
/// are foreign to this crate now that the adapter lives here, and the orphan
/// rule is right to stop it — the conversion is this host's opinion, not
/// something either crate should carry for everyone.
/// What a provider that cannot serve means for a person about to type.
///
/// A table rather than a condition at the call site, for the same reason
/// [`refused`] is one (`docs/adr/0021` §8): every cause gets an answer, and a
/// new cause cannot be added without deciding what the screen says about it.
///
/// `fix` names a command this build has. `None` where nothing this screen can
/// run would help — naming a command that does nothing would be worse than
/// saying nothing, because the person would run it.
pub fn readiness_for(reason: Option<ProviderUnavailableReason>) -> HostReply {
    let (why, fix) = match reason {
        None => {
            return HostReply::Readiness {
                ready: true,
                why: None,
                fix: None,
            }
        }
        Some(ProviderUnavailableReason::NotConfigured) => (tr(SMsg::NoProviderConfigured), None),
        Some(ProviderUnavailableReason::SignedOut) => (tr(SMsg::SignedOutHint), None),
        Some(ProviderUnavailableReason::AuthenticationRequired) => (tr(SMsg::LoginExpired), None),
        Some(ProviderUnavailableReason::UnsupportedBuild) => {
            (tr(SMsg::ProviderUnsupportedByBuild), None)
        }
    };
    HostReply::Readiness {
        ready: false,
        why: Some(why.into()),
        fix: fix.map(str::to_string),
    }
}

/// The runtime's word for a `/diff` scope, from the contract's.
fn workspace_scope(scope: atomcode_host_api::ChangeScope) -> atomcode_coding::WorkspaceScope {
    match scope {
        atomcode_host_api::ChangeScope::Session => atomcode_coding::WorkspaceScope::Session,
        atomcode_host_api::ChangeScope::Workspace => atomcode_coding::WorkspaceScope::Git,
    }
}

/// And what a file's state is called on the wire.
fn file_change(
    status: atomcode_capabilities::worktree_status::Status,
) -> atomcode_host_api::FileChange {
    use atomcode_capabilities::worktree_status::Status as S;
    use atomcode_host_api::FileChange as C;
    match status {
        S::Added => C::Added,
        S::Modified => C::Modified,
        S::Deleted => C::Deleted,
        S::Renamed => C::Renamed,
        S::Copied => C::Copied,
        S::Untracked => C::Untracked,
        S::Conflicted => C::Conflicted,
        S::Other => C::Other,
    }
}

/// A foreign selection must still map to the bucket that supplied the row before
/// the host takes a lease, forks a busy session, or changes the foreground.
pub fn resume_working_dir(
    entry: &atomcode_capabilities::session::CatalogEntry,
    here: std::path::PathBuf,
    across_projects: bool,
) -> Result<std::path::PathBuf, HostError> {
    use atomcode_capabilities::session::SessionManager;
    let dirs = atomcode_coding::config::product_dirs_from_env();
    if entry.project_bucket == SessionManager::project_hash(&here, &dirs) {
        return Ok(here);
    }
    if !across_projects {
        return Err(HostError::Failed {
            message: "Cannot resume a session from another project.".into(),
        });
    }
    if !entry.working_dir.is_dir()
        || SessionManager::project_hash(&entry.working_dir, &dirs) != entry.project_bucket
    {
        return Err(HostError::Failed { message: "The session's project directory is unavailable or belongs to another storage bucket.".into() });
    }
    Ok(entry.working_dir.clone())
}

/// The destination of a session switch, looked up in the catalog. A
/// session with no messages is found but not switchable: say so, instead of
/// answering "not found" for a session that exists.
pub fn find_switchable_entry<'a>(
    entries: &'a [atomcode_capabilities::session::CatalogEntry],
    target: &str,
) -> Result<&'a atomcode_capabilities::session::CatalogEntry, HostError> {
    let entry = unique_stored_entry(entries, target)?;
    if entry.has_conversation() {
        Ok(entry)
    } else {
        Err(HostError::Failed {
            message: "That session has no messages yet, so there is nothing to switch to.".into(),
        })
    }
}

pub fn unique_stored_entry<'a>(
    entries: &'a [atomcode_capabilities::session::CatalogEntry],
    id: &str,
) -> Result<&'a atomcode_capabilities::session::CatalogEntry, HostError> {
    let mut matches = entries.iter().filter(|entry| entry.id == id);
    let entry = matches.next().ok_or(HostError::NotFound)?;
    if matches.next().is_some() {
        return Err(HostError::Failed {
            message: format!("Session {id} exists in multiple project stores."),
        });
    }
    Ok(entry)
}

pub fn refused(error: RuntimeError) -> HostError {
    {
        match error {
            RuntimeError::CancellationPending => HostError::Busy {
                reason: tr(SMsg::RuntimeCancellationPending).into_owned(),
            },
            RuntimeError::Busy => HostError::Busy {
                reason: tr(SMsg::RuntimeBusy).into_owned(),
            },
            RuntimeError::BackgroundJobsRunning { .. } => HostError::Busy {
                reason: error.to_string(),
            },
            RuntimeError::Cancelled => HostError::Cancelled,
            RuntimeError::SessionInUse { id } => HostError::SessionInUse { id },
            RuntimeError::DeliveryFailed | RuntimeError::Unavailable => HostError::Unavailable,
            RuntimeError::ProviderUnavailable(reason) => HostError::ProviderUnavailable {
                reason: match reason {
                    ProviderUnavailableReason::NotConfigured => {
                        atomcode_host_api::ProviderUnavailableReason::NotConfigured
                    }
                    ProviderUnavailableReason::AuthenticationRequired
                    | ProviderUnavailableReason::SignedOut => {
                        atomcode_host_api::ProviderUnavailableReason::AuthenticationRequired
                    }
                    ProviderUnavailableReason::UnsupportedBuild => {
                        atomcode_host_api::ProviderUnavailableReason::UnsupportedBuild
                    }
                },
            },
            RuntimeError::SnapshotUnavailable(_) => HostError::NotFound,
            RuntimeError::InvalidWorkingDirectory(message) => {
                HostError::InvalidWorkingDirectory { message }
            }
            RuntimeError::UndoOutOfRange {
                requested,
                available,
            } => HostError::UndoOutOfRange {
                requested,
                available,
            },
            RuntimeError::RewindPointUnavailable { turn_id } => {
                HostError::RewindPointNotFound { turn: turn_id }
            }
            RuntimeError::GoalUnavailable(message)
            | RuntimeError::CommandRefused(message)
            | RuntimeError::SessionReferenceUnavailable(message) => HostError::Failed { message },
            RuntimeError::CodeRewindUnavailable(message) => {
                HostError::CodeRewindUnavailable { message }
            }
            RuntimeError::RewindConfirmationExpired => HostError::RewindConfirmationExpired,
            RuntimeError::RewindTakesOtherEdits { files, seen } => {
                HostError::RewindTakesOtherEdits { files, seen }
            }
            // Not the host's: a stale question is the handle protocol's, and a
            // policy intervention belongs to the row that raises it.
            other @ (RuntimeError::ReconfigureFailed(_)
            | RuntimeError::StaleRequest { .. }
            | RuntimeError::NoPendingPolicyIntervention
            | RuntimeError::InvalidPolicyRecoveryAction) => HostError::Failed {
                message: other.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod source_tests {
    use super::source_groups;
    use atomcode_i18n::screen::{t as tr, Msg as SMsg};

    /// The product dirs a test hands in: a tree of its own, so the memory tiers
    /// it reports belong to the temp project. Reading the process environment
    /// here made the panel answer for this machine instead of the project under
    /// test — the reason a clean CI passed while any checkout with a memory file
    /// failed.
    fn temp_product_dirs(project: &std::path::Path) -> atomcode_capabilities::ProductDirs {
        atomcode_capabilities::ProductDirs::new(
            project.join("product-tree"),
            atomcode_config::distribution::PROJECT_DIR_NAME,
        )
    }

    #[test]
    fn skill_sources_keep_details_but_provide_a_bounded_status_summary() {
        let project = tempfile::tempdir().unwrap();
        let assets = atomcode_coding::runtime::RuntimeAssetSources {
            skill_dirs: vec![project.path().join("skills")],
            skills: vec![(
                "sample".into(),
                project.path().join("skills/sample/SKILL.md"),
            )],
            skill_diagnostics: vec![
                atomcode_capabilities::skills::SkillDiagnostic {
                    path: project.path().join("old/SKILL.md"),
                    line: None,
                    reason: "overridden by new".into(),
                    warning: false,
                },
                atomcode_capabilities::skills::SkillDiagnostic {
                    path: project.path().join("invalid/SKILL.md"),
                    line: Some(3),
                    reason: "invalid name".into(),
                    warning: true,
                },
            ],
            ..Default::default()
        };
        let groups = source_groups(project.path(), &assets, &temp_product_dirs(project.path()));
        let skills = groups.iter().find(|group| group.label == "Skills").unwrap();
        assert_eq!(skills.files.len(), 4, "detailed sources remain available");
        let summary = skills.summary.as_ref().unwrap();
        assert_eq!(
            summary,
            &tr(SMsg::SourceSkillSummary {
                loaded: 1,
                directories: 1,
                overridden: 1,
                failed: 1
            })
        );
        assert!(!summary.contains("SKILL.md"));
        assert!(summary.contains("/skills"));
    }

    /// Every file the session is configured from is reported, and the ones that
    /// are not there are reported as not there.
    ///
    /// The missing half is the point. A person opens this page because the
    /// agent is not doing what their files say, and the usual answer is that
    /// the file is somewhere else — a list that showed only what it found
    /// would be a list that can never say that.
    #[test]
    fn source_panel_reports_the_loaded_file_after_it_was_renamed() {
        let project = tempfile::tempdir().unwrap();
        let old = project.path().join(".atomcode.md");
        let new = project.path().join("AGENTS.md");
        std::fs::write(&old, "original instructions").unwrap();
        let loaded = atomcode_capabilities::instructions::load_instructions(
            &project.path().join("home"),
            project.path(),
        );
        std::fs::rename(&old, &new).unwrap();
        let assets = atomcode_coding::runtime::RuntimeAssetSources {
            instructions: loaded.sources_on_disk(),
            ..Default::default()
        };
        let groups = source_groups(project.path(), &assets, &temp_product_dirs(project.path()));
        let files: Vec<_> = groups.iter().flat_map(|g| &g.files).collect();
        let original = files
            .iter()
            .find(|f| f.path == old.display().to_string())
            .unwrap();
        assert!(original.present, "the bytes are still loaded");
        assert_eq!(
            original.detail,
            Some(format!(
                "{} · {}",
                tr(SMsg::SourceLoaded),
                tr(SMsg::SourceDiskChanged)
            ))
        );
        let renamed = files
            .iter()
            .find(|f| f.path == new.display().to_string())
            .unwrap();
        assert_eq!(
            renamed.detail,
            Some(format!(
                "{} · {}",
                tr(SMsg::SourceNotLoaded),
                tr(SMsg::SourceDiskChanged)
            ))
        );
    }

    #[test]
    fn a_configuration_file_that_is_not_there_is_still_reported() {
        let project = tempfile::tempdir().expect("a temp dir");
        // One instruction file present, the rest of the layers absent.
        std::fs::write(project.path().join("AGENTS.md"), "# 项目").expect("write");

        let instructions = atomcode_capabilities::instructions::load_instructions(
            &project.path().join("nohome"),
            project.path(),
        );
        let groups = source_groups(
            project.path(),
            &atomcode_coding::runtime::RuntimeAssetSources {
                instructions: instructions.sources_on_disk(),
                ..Default::default()
            },
            &temp_product_dirs(project.path()),
        );
        // Read from the table rather than spelled out, so this asserts *which
        // three groups* there are and not one language's words for them.
        let labels: Vec<&str> = groups.iter().map(|group| group.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                tr(SMsg::SourceConfigFile),
                tr(SMsg::SourceInstructionFiles),
                tr(SMsg::SourceMemoryFiles),
            ]
        );

        let all: Vec<&atomcode_host_api::SourceFile> =
            groups.iter().flat_map(|group| group.files.iter()).collect();
        assert!(
            all.iter().any(|file| file.present),
            "the one that is there is marked found: {all:#?}"
        );
        // Both halves of the list, because they are found two different ways:
        // the instruction layers come from the loader's own answer and
        // everything else from asking the filesystem. A criterion satisfied by
        // one of them would leave the other free to say whatever it liked.
        // Compared by path components, not by string suffix: the tail is written with
        // `/` and Windows reports the same file with `\`, and a string test called that
        // a missing file.
        let by_path = |ends: &str| -> &atomcode_host_api::SourceFile {
            all.iter()
                .find(|file| std::path::Path::new(&file.path).ends_with(ends))
                .unwrap_or_else(|| panic!("{ends}: {all:#?}"))
        };
        assert!(
            by_path("AGENTS.md").present,
            "the loader found the project's instructions"
        );
        assert!(
            !by_path("ATOMCODE.md").present,
            "and says the global layer is absent"
        );
        assert!(
            !by_path(".atomcode/memory.md").present,
            "the filesystem half answers too: this project has no memory file"
        );
        // Every entry carries a path, whether or not it was found — the path is
        // the answer to "then where should it be".
        assert!(
            all.iter().all(|file| !file.path.is_empty()),
            "every entry says where it would be: {all:#?}"
        );
        assert!(
            all.iter().any(|file| file.path.ends_with("AGENTS.md")),
            "the project's own instructions are among them: {all:#?}"
        );
    }

    /// The other half of the pair above: a project memory file that **is** there
    /// is reported as present — and it is the project tier that answers, not the
    /// global one.
    ///
    /// Pinned because the fix for the criterion above moved both tiers onto the
    /// dirs the host hands in. A list that answered "absent" for everything
    /// would satisfy the missing half and still tell a person nothing.
    #[test]
    fn a_project_memory_file_that_is_there_is_reported() {
        let project = tempfile::tempdir().unwrap();
        let dirs = temp_product_dirs(project.path());
        let memory = dirs.project(project.path()).join("memory.md");
        std::fs::create_dir_all(memory.parent().unwrap()).unwrap();
        std::fs::write(&memory, "- 记住这一条\n").unwrap();

        let groups = source_groups(
            project.path(),
            &atomcode_coding::runtime::RuntimeAssetSources::default(),
            &dirs,
        );
        let files: Vec<_> = groups.iter().flat_map(|group| &group.files).collect();
        let project_memory = files
            .iter()
            .find(|file| file.path == memory.display().to_string())
            .expect("the project tier is listed even when it is the one that exists");
        assert!(
            project_memory.present,
            "the project's memory file is reported as present: {files:#?}"
        );

        let global = dirs.user().join("memory.md");
        let global_memory = files
            .iter()
            .find(|file| file.path == global.display().to_string())
            .expect("the global tier carries its path whether or not it is there");
        assert!(
            !global_memory.present,
            "the tree handed in has no global memory file: {files:#?}"
        );
    }
}

#[cfg(test)]
mod completion_tests {
    use super::{persistence_failure, without_a_log};

    #[test]
    fn deferred_goal_questions_do_not_reopen_a_blocking_tui_card() {
        use atomcode_coding::{CodingRuntimeEvent, RuntimeRequest};
        let request = RuntimeRequest {
            id: 900,
            kind: "request_user_input".into(),
            payload: serde_json::json!({"question":"Which?","goal_question_pending":true}),
        };
        assert!(super::translate(CodingRuntimeEvent::Request(request.clone())).is_none());
        let mut ordinary = request;
        ordinary
            .payload
            .as_object_mut()
            .unwrap()
            .remove("goal_question_pending");
        assert!(matches!(
            super::translate(CodingRuntimeEvent::Request(ordinary)),
            Some(atomcode_kernel::event::AgentEvent::Request { id: 900, .. })
        ));
    }

    /// "No log right now" and "no log, ever" are different answers.
    ///
    /// The guard compares a caller's position against the front end's own log.
    /// A screen between Apps has one and cannot be read — refuse. A protocol
    /// server that never had one has nothing to be stale against — allow, the
    /// same answer the guard already gives for a session its feed has never
    /// seen. Answering both with "unavailable" meant a front end with no screen
    /// could never undo anything, which is what this fixed.
    #[test]
    fn a_front_end_that_never_kept_a_log_is_not_stale() {
        assert!(without_a_log(0).is_ok());
        assert!(matches!(
            without_a_log(1),
            Err(atomcode_host_api::HostError::Unavailable)
        ));
        assert!(matches!(
            without_a_log(7),
            Err(atomcode_host_api::HostError::Unavailable)
        ));
    }
    use atomcode_coding::{RuntimeSnapshotError, RuntimeTurnStats, TurnCompletion};
    use atomcode_kernel::event::StopReason;

    /// A turn that finished and a turn whose record was kept are two claims,
    /// and before this only one of them reached a front end.
    ///
    /// The screen lost it entirely and ACP reported it as an internal error —
    /// two different wrong answers to "the log did not get your turn", which is
    /// the one thing a person has to know, because the log is the session's
    /// only authority (`docs/adr/0024`).
    #[test]
    fn a_turn_that_finished_and_a_turn_that_was_kept_are_two_answers() {
        let kept = TurnCompletion::Completed {
            turn_id: 1,
            reason: StopReason::Stopped,
            snapshot: std::sync::Arc::new(atomcode_kernel::message::SessionSnapshot::new(
                Vec::new(),
            )),
            stats: RuntimeTurnStats::default(),
        };
        assert_eq!(persistence_failure(&kept), None);

        let lost = TurnCompletion::SnapshotUnavailable {
            turn_id: 1,
            reason: StopReason::Stopped,
            error: RuntimeSnapshotError {
                message: "磁盘满了".into(),
            },
            stats: RuntimeTurnStats::default(),
        };
        // The reason the turn stopped is the same in both; what differs is
        // whether anybody will be able to read about it later.
        assert_eq!(persistence_failure(&lost).as_deref(), Some("磁盘满了"));
    }
}

/// The runtime's listing in the contract's words. The two say the same thing
/// and are deliberately separate types: one is this product's, the other is
/// what any front end reads (`docs/adr/0021` §2).
fn catalog_tool(listing: atomcode_harness::seams::ToolListing) -> atomcode_host_api::CatalogTool {
    use atomcode_harness::seams::ToolState as Live;
    use atomcode_host_api::ToolState as Wire;
    atomcode_host_api::CatalogTool {
        name: listing.name,
        owner: listing.owner,
        state: match listing.state {
            Live::On => Wire::On,
            Live::OffInSession => Wire::OffInSession,
            Live::ExcludedByConfig => Wire::ExcludedByConfig,
        },
    }
}

/// What a drop of a background job reports.
///
/// **The fact, not a sentence.** When the host could not signal the tree
/// safely, the job stays in the table — and a `Failed` with an English
/// message in it would reach a Chinese screen as English. The fact itself is
/// what a front end needs, so that it can say this in its own language.
///
/// A function rather than an inline match: the direction of that mapping *is*
/// the contract, and a mapping nobody can call is a mapping nobody can check.
fn drop_reply(job_id: String, outcome: DropOutcome) -> Result<HostReply, HostError> {
    match outcome {
        DropOutcome::Dropped => Ok(HostReply::BackgroundJobDropped {
            job_id,
            signalled: true,
        }),
        DropOutcome::Unreachable => Err(HostError::BackgroundJobKept { job_id }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job the host could not safely signal is **kept**, and the report says
    /// so as a fact.
    ///
    /// **The production side of the contract, pinned.** The front end's tests
    /// hand the error to it, so they only pin the consumer; if this mapping
    /// went back to a `Failed` with an English sentence in it, every one of
    /// them would still pass while a Chinese screen showed English again.
    #[test]
    fn a_job_that_could_not_be_signalled_is_reported_as_kept() {
        assert_eq!(
            drop_reply("bg-4".into(), DropOutcome::Unreachable),
            Err(HostError::BackgroundJobKept {
                job_id: "bg-4".into()
            }),
            "the fact is in the contract, so any front end can say it"
        );
        assert_eq!(
            drop_reply("bg-5".into(), DropOutcome::Dropped),
            Ok(HostReply::BackgroundJobDropped {
                job_id: "bg-5".into(),
                signalled: true,
            }),
            "and a job that was signalled says so"
        );
    }

    /// The three states the table can be in, each said in the contract's own
    /// words.
    ///
    /// This is a translation, and a translation can be written backwards: put
    /// `Exited` and `Killed` the wrong way round and every screen shows the
    /// opposite of what happened, with nothing red anywhere.
    #[test]
    fn a_jobs_state_is_said_in_the_contracts_words() {
        let job = |state| JobInfo {
            job_id: "bg-7".into(),
            command: "cargo build".into(),
            state,
            started_at_ms: 1_758_000_000_000,
            left_running: false,
            output_tail: String::new(),
        };
        assert_eq!(
            background_job(job(JobState::Running)).state,
            BackgroundJobState::Running
        );
        assert_eq!(
            background_job(job(JobState::Exited(3))).state,
            BackgroundJobState::Exited { code: 3 }
        );
        assert_eq!(
            background_job(job(JobState::Killed)).state,
            BackgroundJobState::Killed
        );
    }

    /// The rest of the job crosses over as it is.
    #[test]
    fn a_job_keeps_its_facts_across_the_translation() {
        let job = JobInfo {
            job_id: "bg-9".into(),
            command: "npm run dev".into(),
            state: JobState::Running,
            started_at_ms: 1_758_000_000_000,
            left_running: true,
            output_tail: "listening on 3000".into(),
        };
        let said = background_job(job);
        assert_eq!(said.job_id, "bg-9");
        assert_eq!(said.command, "npm run dev");
        assert_eq!(said.started_at, 1_758_000_000_000);
        assert!(said.left_running, "the leftover child still holds the pipe");
        assert_eq!(said.output_tail, "listening on 3000");
    }

    #[test]
    fn find_switchable_entry_tells_missing_from_empty() {
        use atomcode_capabilities::session::{CatalogEntry, CatalogPresence};
        fn entry(id: &str, message_count: usize) -> CatalogEntry {
            CatalogEntry {
                id: id.into(),
                name: String::new(),
                fork_root_id: None,
                project_bucket: "bucket".into(),
                working_dir: std::path::PathBuf::from("/tmp"),
                created_at_ms: 0,
                updated_at_ms: 0,
                message_count,
                turn_count: 0,
                presence: CatalogPresence::NativeOnly,
                needs_newer_version: false,
                unindexed_conversation: false,
                origin: atomcode_capabilities::session::manager::SessionOrigin::Manual,
            }
        }
        let entries = vec![entry("empty", 0), entry("full", 2)];
        assert!(matches!(
            find_switchable_entry(&entries, "ghost"),
            Err(HostError::NotFound)
        ));
        assert!(matches!(
            find_switchable_entry(&entries, "empty"),
            Err(HostError::Failed { message }) if message.contains("no messages")
        ));
        let found = find_switchable_entry(&entries, "full").expect("switchable");
        // #1851: the index never counted the first turn, the log holds it.
        let cut_off = CatalogEntry {
            unindexed_conversation: true,
            ..entry("cut-off", 0)
        };
        let entries_with_cut_off = vec![cut_off];
        assert!(find_switchable_entry(&entries_with_cut_off, "cut-off").is_ok());
        assert_eq!(found.id, "full");
    }

    /// 运行时说了话的事件,不能在转给屏幕的路上被 `_ => None` 吃掉。
    ///
    /// `translate` 的兜底那一臂把**每一种没列出来的事件**扔掉,而其中几种是这块
    /// 屏幕唯一能听到它们的地方:识图为什么失败、为什么没有可用的 provider、
    /// 压缩被打断了。三条的共同形状是**没有任何一处说它没生效** —— 图只剩一个
    /// `[图片识别失败]` 标记,provider 那条连标记都没有。
    ///
    /// 判的是「有没有话出来」,不是那句话长什么样:措辞归语言表,这里要钉的是
    /// 那一臂还在。
    #[test]
    fn what_the_runtime_said_is_not_dropped_on_the_way_to_the_screen() {
        let words = |event| match translate(event) {
            Some(AgentEvent::Error { message, .. }) => message,
            other => panic!("没有话出来:{other:?}"),
        };

        let said = words(CodingRuntimeEvent::VisionPreprocessFailed {
            reason: "VL-NOT-CONFIGURED".into(),
        });
        assert!(said.contains("VL-NOT-CONFIGURED"), "原因带上了:{said}");

        let said = words(CodingRuntimeEvent::ProviderUnavailable {
            reason: atomcode_coding::ProviderUnavailableReason::AuthenticationRequired,
            forced: false,
        });
        assert!(!said.trim().is_empty(), "说了为什么用不了:{said}");

        let said = words(CodingRuntimeEvent::CompactionFinished {
            completion: CompactionCompletion::Interrupted {
                trigger: atomcode_kernel::message::CompactTrigger::Manual { focus: None },
                reason: atomcode_coding::CompactionInterruption::RuntimeReconfigured,
            },
        });
        assert!(!said.trim().is_empty(), "打断了也要说:{said}");
    }

    /// 两个开关真的管用 —— 拨了不响,和拨了没反应,是两件事。
    ///
    /// `notifications.enabled` / `notifications.bell` 一直在设置面板里列着,
    /// **而新屏幕一处都没接**:拨了没有任何反应。底层那份实现是好的
    /// (`capabilities::notify`),只是除了 headless 没人调。
    ///
    /// 判的是**这条路上有没有那个开关的分支**:两个都关时一个字节都不该往外发。
    /// 真弹不弹窗是操作系统的事,不在这儿判。
    #[test]
    fn the_two_notification_switches_are_actually_read() {
        use atomcode_config::config::NotificationConfig;
        let off = NotificationConfig {
            enabled: false,
            bell: false,
            ..Default::default()
        };
        assert!(
            !would_notify(&off),
            "两个都关着的时候,这条路必须在发出去之前就停住"
        );
        for on in [
            NotificationConfig {
                enabled: true,
                bell: false,
                ..Default::default()
            },
            NotificationConfig {
                enabled: false,
                bell: true,
                ..Default::default()
            },
        ] {
            assert!(would_notify(&on), "任一个开着就要往下走:{on:?}");
        }
    }

    /// 而且这条路真的被走到了 —— 开关管用,没人调它照样没用。
    ///
    /// 读这个文件判,因为真的走一遍要一个操作系统通知中心:`notify_turn` 要
    /// 回合终态,`notify_waiting` 要一次真的审批请求,两者都在事件循环里,而
    /// 那个循环要一个活的运行时。上面那条只钉了"开关读没读",它在没人调用
    /// 的时候照样全绿 —— 这正是这一轮反复撞的形状。
    #[test]
    fn the_event_loop_actually_asks_for_a_notification() {
        // 测试模块之前的那半。**这一刀是必须的**:不切的话,下面那两个
        // 字符串字面量自己就是两次命中 —— 删掉真正的调用点它照样全绿。
        // 第一版就是这么写的,做阴性对照时当场抳出来了。
        let source = include_str!("lib.rs");
        let production = source.split("\n#[cfg(test)]").next().expect("the file");
        for (hook, at) in [
            ("notify_turn(&", "TurnFinished"),
            ("notify_waiting(&", "Request"),
        ] {
            assert!(
                production.contains(hook),
                "`{hook}` 只有定义没有调用点 —— {at} 那一臂没接上通知"
            );
        }
    }

    #[test]
    fn goal_recovery_is_not_a_pause_in_the_host_projection() {
        use atomcode_coding::{GoalPhase, GoalProgress, GoalRecoveryKind, GoalRecoveryProgress};
        let mut goal = GoalProgress {
            control_id: uuid::Uuid::nil(),
            active: true,
            terminal: None,
            phase: GoalPhase::Pursuing,
            round: 1,
            max_rounds: None,
            elapsed_secs: 1,
            condition: "objective".into(),
            last_reason: Some("retrying provider".into()),
            recovery: Some(GoalRecoveryProgress {
                kind: GoalRecoveryKind::Provider,
                waiting_for_quota: false,
                attempt: 1,
                max_attempts: 3,
                retry_in_secs: 30,
            }),
            report: Default::default(),
            evaluation_ready: false,
        };
        let running = running_of_goal(goal.clone());
        assert!(running.recovering);
        assert_eq!(running.retry_in_secs, Some(30));
        assert_eq!(running.paused, None);
        assert_eq!(
            running.goal_stage,
            Some(atomcode_host_api::GoalStage::Recovering)
        );
        assert!(!running.waiting_for_quota);
        goal.recovery.as_mut().unwrap().waiting_for_quota = true;
        assert!(running_of_goal(goal.clone()).waiting_for_quota);
        goal.recovery.as_mut().unwrap().waiting_for_quota = false;
        goal.recovery.as_mut().unwrap().kind = GoalRecoveryKind::Evaluator;
        assert_eq!(
            running_of_goal(goal.clone()).goal_stage,
            Some(atomcode_host_api::GoalStage::Evaluating)
        );
        goal.recovery.as_mut().unwrap().retry_in_secs = 0;
        assert_eq!(running_of_goal(goal.clone()).retry_in_secs, Some(0));
        goal.recovery = None;
        goal.last_reason = Some("coverage needs verification".into());
        let continued = running_of_goal(goal.clone());
        assert_eq!(
            continued.goal_stage,
            Some(atomcode_host_api::GoalStage::Continuing)
        );
        assert_eq!(
            continued.goal_detail.as_deref(),
            Some("coverage needs verification")
        );
        goal.round = 0;
        assert_eq!(
            running_of_goal(goal.clone()).goal_stage,
            Some(atomcode_host_api::GoalStage::Working)
        );
        goal.active = false;
        goal.phase = GoalPhase::PausedAtCap;
        goal.terminal = Some(atomcode_coding::GoalTerminal::Stopped);
        goal.last_reason = Some("provider recovery budget exhausted".into());
        let paused = active_goal(goal.clone()).expect("a budget pause stays visible");
        assert!(!paused.recovering);
        assert_eq!(paused.retry_in_secs, None);
        assert_eq!(
            paused.paused.as_deref(),
            Some("provider recovery budget exhausted")
        );
        for phase in [GoalPhase::Satisfied, GoalPhase::Ended] {
            goal.phase = phase;
            assert!(active_goal(goal.clone()).is_none());
            let ended = running_of_goal(goal.clone());
            assert_eq!(
                ended.goal_stage, None,
                "a finished goal cannot still be paused"
            );
            assert_eq!(ended.paused, None);
        }
        assert!(active_loop(atomcode_coding::LoopProgress {
            active: false,
            round: 2,
            elapsed_secs: 3,
            label: "repeat".into(),
            last_reason: Some("stopped".into()),
            recovery: None,
        })
        .is_none());
    }

    /// 目标结束时,「达成」和「判不了算不算达成」不能长得一样。
    ///
    /// 徽标消失是两者共有的,所以只看屏幕的话第二种会被当成第一种 —— 人以为
    /// 目标完成了。停死、评估失败是暂停,原因在目标状态里,
    /// 在这儿再说一遍就是说两遍;人自己停的
    /// (`Cancelled`)命令已经答过一句了。
    #[test]
    fn goal_projection_keeps_cumulative_usage_and_unknown_checkpoint_history() {
        let mut progress = atomcode_coding::GoalProgress {
            control_id: uuid::Uuid::nil(),
            active: true,
            terminal: None,
            phase: atomcode_coding::GoalPhase::Pursuing,
            round: 2,
            max_rounds: None,
            elapsed_secs: 120,
            condition: "finish".into(),
            last_reason: None,
            recovery: None,
            evaluation_ready: false,
            report: atomcode_coding::GoalRunReport {
                usage: Some(atomcode_coding::GoalTokenUsage {
                    input: 10_000,
                    output: 500,
                    cached: 7_000,
                }),
                ..Default::default()
            },
        };
        let running = running_of_goal(progress.clone());
        assert_eq!(running.elapsed_secs, 120);
        assert_eq!(
            running.usage,
            Some(atomcode_host_api::TokenTotals {
                input: 10_000,
                output: 500,
                cached: 7_000
            })
        );
        progress.report.usage = None;
        assert_eq!(running_of_goal(progress).usage, None);
    }

    #[test]
    fn a_goal_that_ended_says_which_of_the_two_silent_endings_it_was() {
        use atomcode_coding::{GoalPhase, GoalProgress, GoalTerminal};
        let ended = |terminal, last_reason| {
            goal_ending(&GoalProgress {
                control_id: uuid::Uuid::nil(),
                report: Default::default(),
                evaluation_ready: false,
                recovery: None,
                active: false,
                terminal: Some(terminal),
                phase: GoalPhase::Pursuing,
                round: 3,
                max_rounds: None,
                elapsed_secs: 0,
                condition: "测试全绿 z8k".into(),
                last_reason,
            })
        };
        assert_eq!(ended(GoalTerminal::Met, None), Some(true), "达成要说");
        assert_eq!(
            ended(GoalTerminal::Stopped, None),
            Some(false),
            "判不了也要说,而且和达成不是一种"
        );

        // 运行时已经给了原因的那一种,这里不再说 —— 否则同一件事说两遍。
        assert_eq!(ended(GoalTerminal::Stopped, Some("卡住了".into())), None);
        assert_eq!(ended(GoalTerminal::Failed, None), None);
        // 人自己停的,命令已经答过「目标停了。」
        assert_eq!(ended(GoalTerminal::Cancelled, None), None);
    }
}

#[cfg(test)]
mod heading_tests {
    use super::heading;
    use atomcode_capabilities::session::{SessionManager, SessionMeta, StorageOwner};
    use atomcode_kernel::session::{LoggedEvent, SessionEvent, SessionHeader};

    /// A session left with its placeholder name is shown by its first prompt,
    /// not `session-<id>`; a real name is kept as it is.
    #[test]
    fn a_placeholder_name_reads_as_the_first_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionManager::with_root(dir.path().join("0123456789abcdef"));
        let id = "7d0c2b1e-0000-4000-8000-000000000001";
        let lease = store.acquire_lease(id).unwrap();
        let mut meta = SessionMeta::new(id, "/workspace", 1_000);
        meta.owner = StorageOwner::Native;
        store
            .create_event_session(&lease, &SessionHeader::new(id), &meta)
            .unwrap();
        store
            .append_events(
                &lease,
                &[LoggedEvent {
                    seq: 1,
                    at: 0,
                    event: SessionEvent::UserMessage {
                        turn: 1,
                        text: "整理 v5.2.9 的更新日志".into(),
                        images: Vec::new(),
                    },
                }],
            )
            .unwrap();

        let placeholder = Some(format!("session-{id}"));
        assert_eq!(
            heading(&store, id, placeholder).as_deref(),
            Some("整理 v5.2.9 的更新日志")
        );
        assert_eq!(
            heading(&store, id, Some("发布前检查".into())).as_deref(),
            Some("发布前检查")
        );
    }
}

#[cfg(test)]
mod window_label_tests {
    use super::window_label;

    #[test]
    fn a_window_is_named_by_its_length_not_the_services_sentence() {
        let sentence = || "当前窗口结束即重置额度（每 5 小时一个窗口）".to_string();
        assert_eq!(window_label(18_000, sentence()), "5h");
        assert_eq!(window_label(86_400, sentence()), "1d");
        assert_eq!(window_label(604_800, sentence()), "7d");
        assert_eq!(window_label(30 * 86_400, sentence()), "30d");
        assert_eq!(window_label(1_800, sentence()), "30m");
        // A length nobody reported: the service's own words beat an invented name.
        assert_eq!(window_label(0, sentence()), sentence());
        assert_eq!(window_label(7_777, sentence()), sentence());
    }
}
