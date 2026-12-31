//! `/login` on the new screen: the same flow tuix's `/login` ran.
//!
//! Credentials and provider configuration are launcher concerns.
//!
//! **No modal.** tuix's `/login` never took the screen over: the QR code, the
//! URL, each step and the setup report went into scrollback through
//! `UiLine::CommandOutput`, with the input box still there. The same here — the
//! lines go into the conversation as the flow walks, which is what
//! [`atomcode_harness::seams::UserInterface::say`] is for. A modal would make
//! the report a frame the person has to read before it closes, and put a
//! finished step between them and the input box.
//!
//! tuix 的语义（`run_login_flow`, `atomcode-tuix/src/event_loop/commands.rs`）:
//!
//! 1. 未登录 → OAuth（QR + 轮询），凭据落盘；
//! 2. 然后**总是**跑 codingplan setup（claim/models/status，会更新已登录账号的
//!    codingplan 配置——「/login 是唯一的规范入口，/codingplan 已并入它」）;
//! 3. setup 报 `auth_expired`（本地 token 还没过期但服务端拒了）→ 再走**一次**
//!    OAuth，重跑 setup；
//! 4. 配置要落盘才写盘（半途而废的 setup 不写），并通过 SignIn 把刚保存的配置应用到当前会话。

use atomcode_i18n::screen::{t as tr, Msg as SMsg};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use atomcode_harness::seams::{UiSvc, UserInterface};
use atomcode_plexus::{Context, Plugin};
use atomcode_tui::command::{Category, Command, CommandSet, Outcome};
use atomcode_tui::model_setup::{LoginAttempt, ModelSetup};
use atomcode_tui::plugin::{AgentClientSvc, CommandsSvc, ModelSetupSvc, Repaint, RepaintSvc};
use serde_json::Value;

/// The row's name.
pub const ROW: &str = "tui-login";

/// The command this row takes over from the screen's shipped one.
pub const COMMAND: &str = "login";

pub fn row_layer() -> String {
    format!("[[insert]]\nname = \"{ROW}\"\n")
}

/// Mounts the command.
pub struct LoginRow {
    pub model_setup: Arc<ModelSetup>,
    pub config_path: PathBuf,
    pub telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
}

#[async_trait]
impl Plugin for LoginRow {
    fn name(&self) -> &'static str {
        ROW
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tui-commands"]
    }
    fn provides(&self) -> &'static [&'static str] {
        &["tui-model-setup"]
    }
    fn description(&self) -> &'static str {
        "signing in: OAuth when needed, and what the account is entitled to"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let commands = ctx.require::<CommandsSvc>().map_err(|e| e.to_string())?;
        let client = ctx.require::<AgentClientSvc>().map_err(|e| e.to_string())?;
        let repaint = ctx.service::<RepaintSvc>();
        // Taken now, in an async context: the flow runs on a blocking thread,
        // which has no runtime of its own to spawn the reload onto.
        let runtime_handle = tokio::runtime::Handle::current();
        let telemetry = self.telemetry.clone();
        let path = self.config_path.clone();
        let model_setup = self.model_setup.clone();
        let _ = ctx
            .provide::<ModelSetupSvc>(model_setup.clone())
            .map_err(|e| e.to_string())?;
        let set = Arc::new(LoginCommands {
            start: Arc::new(move |ui| {
                let Some(flight) = model_setup.start_login() else {
                    return false;
                };
                let telemetry = telemetry.clone();
                let path = path.clone();
                let client = client.clone();
                let runtime_handle = runtime_handle.clone();
                let repaint = repaint.clone();
                // The worker owns this attempt across credential I/O, authorization,
                // and the live reload. The UI keeps accepting keys in the meantime.
                tokio::task::spawn_blocking(move || {
                    let world = World::production(
                        telemetry,
                        path,
                        client,
                        runtime_handle,
                        repaint.clone(),
                        ui.clone(),
                        flight.attempt.clone(),
                    );
                    let painted = || {
                        if let Some(repaint) = repaint.as_ref() {
                            repaint.now();
                        }
                    };
                    run_login_flow_with(&world, &ui, &painted, Some(&flight.attempt));
                    drop(flight);
                    painted();
                });
                true
            }),
        });
        commands.add(set)?;
        Ok(())
    }
}

/// What the command sets going — a seam, so a criterion hands over something
/// that does not open a browser.
type StartFlow = Arc<dyn Fn(Arc<dyn UserInterface>) -> bool + Send + Sync>;

struct LoginCommands {
    start: StartFlow,
}

#[async_trait]
impl CommandSet for LoginCommands {
    fn id(&self) -> &'static str {
        "cmd-tui-login"
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command::said(COMMAND, tr(SMsg::CmdAboutTuiLogin)).with_category(Category::Config)]
    }
    /// Takes the screen's shipped `/login` over rather than colliding with it:
    /// that one only re-read configuration, so a person who had just logged out
    /// got "requires login — run `/login`" from the very command they ran.
    fn overrides(&self) -> Vec<&'static str> {
        vec![COMMAND]
    }
    async fn run(&self, _name: &str, _args: &str, ctx: &Context) -> Outcome {
        let ui = match ctx.require::<UiSvc>() {
            Ok(ui) => ui,
            Err(error) => return Outcome::Refused(error.to_string()),
        };
        if !(self.start)(ui) {
            return Outcome::Refused(tr(SMsg::LoginAlreadyRunning).into_owned());
        }
        // Nothing to say yet: the flow says it as it goes, into the
        // conversation. A command that answered here would be answering before
        // the thing it was asked for has happened.
        Outcome::Quiet
    }
}

/// Everything the flow reaches outside itself, as one value.
///
/// A struct rather than free calls because the sequence *is* the claim — "no
/// login prompt when already signed in", "one more OAuth when the server
/// disowned the token", "write the configuration only if setup got through" —
/// and none of those can be pinned while the flow talks to a server. Production
/// fills it with the real world ([`World::production`]); a criterion fills it
/// with a recording.
struct World {
    /// Read once, where `is_logged_in()` would be read.
    logged_in: bool,
    /// The configuration as it stands, where setup would read it.
    load: Arc<dyn Fn() -> atomcode_config::config::Config + Send + Sync>,
    /// One OAuth round: URL + QR, poll, exchange, save. Says what it is doing.
    login: Arc<dyn Fn(&dyn Say) -> Result<(), String> + Send + Sync>,
    /// claim/models/status.
    setup: Arc<
        dyn Fn(
                atomcode_config::config::Config,
            ) -> Result<
                (
                    atomcode_config::config::Config,
                    atomcode_codingplan::SetupReport,
                ),
                String,
            > + Send
            + Sync,
    >,
    /// Persist what setup worked out. Called only when the report says to.
    save: Arc<
        dyn Fn(
                &atomcode_config::config::Config,
                &atomcode_codingplan::SetupReport,
            ) -> Result<(), String>
            + Send
            + Sync,
    >,
    /// Tell whatever is alive that the configuration changed.
    reload: Arc<dyn Fn(&dyn Say) + Send + Sync>,
}

// This is a presentation eligibility check, not a pending-task owner. Any
// newer fact, active turn, or navigation invalidates the hint across reload.
fn rate_limited_turn(client: &atomcode_tui::plugin::AgentClient) -> Option<u64> {
    if client.session() != client.root() || !client.root_settled() {
        return None;
    }
    is_rate_limited(&client.events()).then(|| client.root_high())
}

fn is_rate_limited(events: &[atomcode_kernel::session::LoggedEvent]) -> bool {
    use atomcode_kernel::{event::StopReason, session::SessionEvent};
    let boundary = events.iter().rev().find(|logged| {
        matches!(
            logged.event,
            SessionEvent::TurnStart { .. }
                | SessionEvent::UserMessage { .. }
                | SessionEvent::TurnEnd { .. }
                | SessionEvent::Rewound { .. }
                | SessionEvent::Stopped { .. }
        )
    });
    boundary.is_some_and(|logged| {
        matches!(
            logged.event,
            SessionEvent::TurnEnd {
                stop: StopReason::RateLimited,
                ..
            }
        )
    })
}

fn quota_available(reply: &atomcode_host_api::HostReply) -> bool {
    let atomcode_host_api::HostReply::Usage {
        windows,
        unavailable: None,
        ..
    } = reply
    else {
        return false;
    };
    // Match the runtime's active rolling windows, excluding retired monthly meters.
    let mut windows = windows
        .iter()
        .filter(|window| window.window_seconds > 0 && window.window_seconds <= 18_000)
        .peekable();
    windows.peek().is_some() && windows.all(|window| !window.exhausted)
}

/// Where the flow's lines go.
///
/// A trait rather than the `UserInterface` itself so a criterion can read them:
/// "the QR went to the conversation, not to a modal" is exactly the claim, and
/// it is not assertable through a screen.
trait Say: Send + Sync {
    fn say(&self, text: &str);
    fn show_qr(&self, data: &str);
}

/// The screen's front end, seen as somewhere lines go.
struct ScreenSay<'a>(Arc<dyn UserInterface>, Option<&'a LoginAttempt>);

impl Say for ScreenSay<'_> {
    fn say(&self, text: &str) {
        if !self.1.is_some_and(LoginAttempt::cancelled) {
            self.0.say(text);
        }
    }

    fn show_qr(&self, data: &str) {
        if !self.1.is_some_and(LoginAttempt::cancelled) {
            self.0.show_qr(data);
        }
    }
}

impl World {
    /// The real one, wired for this launcher.
    fn production(
        telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
        config_path: PathBuf,
        client: Arc<atomcode_tui::plugin::AgentClient>,
        runtime_handle: tokio::runtime::Handle,
        repaint: Option<Arc<dyn Repaint>>,
        ui: Arc<dyn UserInterface>,
        attempt: Arc<LoginAttempt>,
    ) -> Self {
        let load_path = config_path.clone();
        let load =
            Arc::new(move || atomcode_config::config::Config::load(&load_path).unwrap_or_default());

        let login_telemetry = telemetry.clone();
        let login_repaint = repaint.clone();
        let login = Arc::new(move |say: &dyn Say| {
            run_oauth(say, &login_telemetry, &attempt, login_repaint.as_deref())
        });

        // codingplan's `Client` wraps `reqwest::blocking::Client`, which stands
        // up a tokio runtime of its own and panics when dropped on an async
        // worker — the same reason the TUI's slash commands run on blocking
        // threads. `std::thread` (not `spawn_blocking`) because this whole flow
        // is already on one, and nesting is how that panic comes back.
        let setup_telemetry = telemetry.clone();
        let setup = Arc::new(move |config: atomcode_config::config::Config| {
            let tel = setup_telemetry.clone();
            std::thread::spawn(move || {
                let mut cfg = config;
                let report = atomcode_codingplan::run(
                    &mut cfg,
                    atomcode_coding::config::product_dirs_from_env().user(),
                    tel.as_ref(),
                    atomcode_codingplan::DefaultModelPolicy::AdoptServerDefault,
                );
                (cfg, report)
            })
            .join()
            .map_err(|_| tr(SMsg::SetupThreadDied).into_owned())
            .and_then(|(cfg, report)| report.map(|r| (cfg, r)).map_err(|e| format!("{e:#}")))
        });

        let save_path = config_path.clone();
        let save = Arc::new(
            move |config: &atomcode_config::config::Config,
                  report: &atomcode_codingplan::SetupReport| {
                atomcode_config::ConfigStore::new(save_path.clone())
                    .update(|latest| {
                        atomcode_codingplan::merge_successful_config(
                            latest,
                            config,
                            report,
                            atomcode_codingplan::DefaultModelPolicy::AdoptServerDefault,
                        )
                    })
                    .map_err(|error| format!("{error:#}"))?;
                // Non-fatal: the configuration already landed, and only the
                // staleness hint would be miscounted, which the next run
                // corrects.
                let _ = atomcode_codingplan::write_last_sync_now(
                    atomcode_coding::config::product_dirs_from_env().user(),
                );
                Ok(())
            },
        );

        let reload = Arc::new(move |say: &dyn Say| {
            let Some(control) = client.control() else {
                return;
            };
            let root = client.root();
            let paused_at = rate_limited_turn(&client);
            let client = client.clone();
            let repaint = repaint.clone();
            // Keep this attempt open until the live configuration has answered.
            // The caller is on a blocking worker, so the TUI stays responsive.
            let _ = say;
            let screen = ui.clone();
            runtime_handle.block_on(async move {
                match control
                    .call(atomcode_host_api::HostCommand::SignIn {
                        session: root.clone(),
                    })
                    .await
                {
                    Err(error) => screen.say(&tr(SMsg::ConfigWrittenReloadFailedCli {
                        error: &crate::tui_tools::said(error),
                    })),
                    Ok(atomcode_host_api::HostReply::DoneWithNote { note }) => screen.say(&note),
                    Ok(_) => {
                        // A successful sign-in says nothing about remaining quota.
                        // Ask the newly configured provider, without submitting work.
                        if let Some(paused_at) = paused_at {
                            let usage = control
                                .call(atomcode_host_api::HostCommand::Usage {
                                    session: root.clone(),
                                    windows_only: true,
                                })
                                .await;
                            if client.root() == root
                                && rate_limited_turn(&client) == Some(paused_at)
                                && usage.as_ref().is_ok_and(quota_available)
                            {
                                screen.say(&tr(SMsg::QuotaAvailableContinueManually));
                            }
                        }
                    }
                }
                if let Some(repaint) = repaint.as_ref() {
                    repaint.now();
                }
            });
        });

        Self {
            logged_in: atomcode_auth::is_logged_in(
                atomcode_coding::config::product_dirs_from_env().user(),
            ),
            load,
            login,
            setup,
            save,
            reload,
        }
    }
}

/// The sequence, with the world handed in.
///
/// This is what the criteria drive: with a recording world, "already signed in
/// means no login prompt" is an assertion instead of a hope.
fn run_login_flow_with(
    world: &World,
    ui: &Arc<dyn UserInterface>,
    painted: &dyn Fn(),
    attempt: Option<&LoginAttempt>,
) {
    let sink = ScreenSay(ui.clone(), attempt);
    let say = |lines: String| {
        sink.say(&lines);
        painted();
    };

    // Phase 1: 未登录才走 OAuth。已登录的账号不动，Phase 2 会用它的 token 把
    // codingplan 配置刷新一遍 —— 再弹一次登录是要人重做已经做过的事。
    if !world.logged_in {
        match (world.login)(&sink) {
            Ok(()) => say(tr(SMsg::SignedInSettingUpProvider).into_owned()),
            Err(error) => {
                say(error);
                return;
            }
        }
    } else {
        if attempt.is_some_and(|attempt| !attempt.begin_completion()) {
            return;
        }
        say(tr(SMsg::AlreadySignedInRefreshing).into_owned());
    }

    // Phase 2: claim/models/status。
    let (mut prepared_config, mut report) = match (world.setup)((world.load)()) {
        Ok(pair) => pair,
        Err(error) => {
            say(tr(SMsg::InternalError { error: &error }).into_owned());
            return;
        }
    };

    // Phase 3: auth_expired —— 本地 token 还没过期但服务端拒了（被吊销、
    // refresh 死了）。再走一次 OAuth，重跑 setup。只有一次，不循环。
    if report.auth_expired {
        if let Some(attempt) = attempt {
            attempt.wait_for_authorization();
        }
        say(tr(SMsg::TokenRejectedSigningInAgain).into_owned());
        if let Err(error) = (world.login)(&sink) {
            say(error);
            return;
        }
        say(tr(SMsg::SignedInAgainRerunningSetup).into_owned());
        match (world.setup)(prepared_config.clone()) {
            Ok((cfg, r)) => {
                prepared_config = cfg;
                report = r;
            }
            Err(error) => {
                say(tr(SMsg::InternalError { error: &error }).into_owned());
                return;
            }
        }
    }

    // Phase 4: 配置要落盘才写盘 —— 半途而废的 setup 不写。
    if report.should_persist_config() {
        if let Err(error) = (world.save)(&prepared_config, &report) {
            say(tr(SMsg::ConfigNotWritten { error: &error }).into_owned());
            return;
        }
    }

    // The configuration is on disk, but the live graph still needs it.
    // SignIn applies the persisted default even with an unchanged file or a
    // launch-time model override. The session stays.
    (world.reload)(&sink);

    // **The report, in the conversation** — the same lines tuix rendered, said
    // into scrollback rather than held in a frame that closes over them.
    say(report.render());
}

/// One OAuth round: QR + URL into the conversation, poll to the end, exchange
/// and save.
///
/// **The save is not optional.** `LoginSession::finish` performs the token
/// exchange and *hands the credentials back* — writing them down is the
/// caller's step, which is why both other callers spell it out
/// (`atomcode login`, tuix's `run_login_flow`). Leaving it out is what this
/// command did, and how it looks is not an error but a **second, worse login**:
/// `is_logged_in()` still answers no, so the codingplan setup below runs its own
/// `step_login`, which reaches for the stdout-driven `oauth::login(atomcode_coding::config::product_dirs_from_env().user(), )` and prints
/// an English URL banner straight onto the frame — the URL landing past the
/// border because stdout was never the screen.
fn run_oauth(
    say: &dyn Say,
    telemetry: &Option<Arc<atomcode_telemetry::Telemetry>>,
    attempt: &LoginAttempt,
    repaint: Option<&dyn Repaint>,
) -> Result<(), String> {
    let cancelled = || tr(SMsg::LoginCancelled).into_owned();
    if attempt.cancelled() {
        return Err(cancelled());
    }
    let session = atomcode_auth::oauth::start_login().map_err(|error| {
        tr(SMsg::LoginCouldNotStart {
            error: &format!("{error:#}"),
        })
        .into_owned()
    })?;
    if attempt.cancelled() {
        return Err(cancelled());
    }
    let in_setup = attempt.display_in_setup(session.url());
    if in_setup {
        if let Some(repaint) = repaint {
            repaint.now();
        }
    } else {
        show_login_chrome(say, session.url());
        say.say(&tr(SMsg::LoginCancelKey));
    }

    if attempt.cancelled() {
        return Err(cancelled());
    }
    // 把页面直接送到人面前，省掉一次复制粘贴：走本机自己的 opener —— 鸿蒙 PC 上
    // 就是设备浏览器经 `aa`（见 capabilities::open_file）。best-effort：二维码和
    // URL 反正留在屏幕上，错过了没有损失；但错过要说出来，不然寂静会被读成
    // "已经打开了"。
    if let Err(reason) = atomcode_capabilities::tools::open_file::open_local_url_sync(session.url())
    {
        say.say(&tr(SMsg::LoginAutoOpenFailed { reason: &reason }).into_owned());
    }

    let ticks = session.spawn_poller(Duration::from_secs(2));
    loop {
        if attempt.cancelled() {
            return Err(cancelled());
        }
        match ticks.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok(atomcode_auth::oauth::PollOutcome::Authorized)) => break,
            Ok(Ok(atomcode_auth::oauth::PollOutcome::Pending)) => continue,
            Ok(Err(error)) => {
                return Err(tr(SMsg::LoginFailed {
                    error: &format!("{error:#}"),
                })
                .into_owned())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(tr(SMsg::LoginNoAnswer).into_owned());
            }
        }
    }
    if !attempt.begin_completion() {
        return Err(cancelled());
    }
    drop(ticks);
    if let Some(repaint) = repaint {
        repaint.now();
    }

    let auth = session
        .finish(
            atomcode_coding::config::product_dirs_from_env().user(),
            telemetry.as_ref(),
        )
        .map_err(|error| {
            tr(SMsg::TokenExchangeFailed {
                error: &format!("{error:#}"),
            })
            .into_owned()
        })?;
    keep_credentials(&auth)
}

/// Write down what a login just earned.
///
/// Apart from [`run_oauth`] because it is the step that is easy to forget and
/// hard to notice: the exchange succeeds, the process holds a good `AuthInfo`,
/// and nothing on disk changes — so `is_logged_in()` keeps answering no and the
/// next thing that wants a token goes and asks for another login. Naming it and
/// testing it is what keeps that from being a silent gap again.
fn keep_credentials(auth: &atomcode_auth::AuthInfo) -> Result<(), String> {
    atomcode_auth::save_auth(
        atomcode_coding::config::product_dirs_from_env().user(),
        auth,
    )
    .map_err(|error| {
        tr(SMsg::SignedInCredentialsNotSaved {
            error: &format!("{error:#}"),
        })
        .into_owned()
    })
}

/// What the person reads while they reach for their phone: a semantic picture,
/// then the URL as the fallback every front end can show.
fn show_login_chrome(say: &dyn Say, url: &str) {
    say.show_qr(url);
    say.say(&format!("{}\n{url}", tr(SMsg::ScanOrOpen)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn only_the_latest_turn_can_qualify_for_the_quota_hint() {
        use atomcode_kernel::{
            event::StopReason,
            session::{LoggedEvent, SessionEvent},
        };
        let mut events = vec![];
        assert!(!is_rate_limited(&events));
        events.push(LoggedEvent {
            seq: 1,
            at: 0,
            event: SessionEvent::TurnEnd {
                turn: 1,
                stop: StopReason::RateLimited,
                error: None,
            },
        });
        assert!(is_rate_limited(&events));
        events.push(LoggedEvent {
            seq: 2,
            at: 0,
            event: SessionEvent::TurnStart { turn: 2 },
        });
        assert!(!is_rate_limited(&events));
        for stop in [
            StopReason::Stopped,
            StopReason::MaxRounds,
            StopReason::ProviderError,
        ] {
            events.push(LoggedEvent {
                seq: 3,
                at: 0,
                event: SessionEvent::TurnEnd {
                    turn: 2,
                    stop,
                    error: None,
                },
            });
            assert!(!is_rate_limited(&events));
        }
    }

    #[test]
    fn quota_hint_requires_known_non_exhausted_windows() {
        fn reply(
            windows: serde_json::Value,
            unavailable: serde_json::Value,
        ) -> atomcode_host_api::HostReply {
            serde_json::from_value(serde_json::json!({
                "Usage": { "windows": windows, "unavailable": unavailable,
                "plan": null, "stats": null, "stats_unavailable": null }
            }))
            .expect("usage reply")
        }
        let window = serde_json::json!({
            "label": "5h", "exhausted": false, "resets_at": "",
            "resets_in_seconds": 0, "window_seconds": 18000
        });
        assert!(!quota_available(&reply(
            serde_json::json!([]),
            serde_json::Value::Null
        )));
        assert!(quota_available(&reply(
            serde_json::json!([window.clone()]),
            serde_json::Value::Null
        )));
        assert!(!quota_available(&reply(
            serde_json::json!([window.clone()]),
            serde_json::json!("offline")
        )));
        let mut retired = window.clone();
        retired["window_seconds"] = serde_json::json!(30 * 86400);
        retired["exhausted"] = serde_json::json!(true);
        assert!(quota_available(&reply(
            serde_json::json!([window.clone(), retired.clone()]),
            serde_json::Value::Null
        )));
        assert!(!quota_available(&reply(
            serde_json::json!([retired]),
            serde_json::Value::Null
        )));
        let mut exhausted = window.clone();
        exhausted["exhausted"] = serde_json::json!(true);
        assert!(!quota_available(&reply(
            serde_json::json!([window, exhausted]),
            serde_json::Value::Null
        )));
    }

    /// A front end that only keeps what it was told.
    ///
    /// The claim is about **where the lines went**, so the lines are what the
    /// criterion has to be able to read — which a real screen cannot offer.
    #[derive(Default)]
    struct Recording {
        said: std::sync::Mutex<Vec<String>>,
        qr: std::sync::Mutex<Vec<String>>,
    }

    impl Say for Recording {
        fn say(&self, text: &str) {
            self.said
                .lock()
                .expect("recording poisoned")
                .push(text.to_string());
        }

        fn show_qr(&self, data: &str) {
            self.qr
                .lock()
                .expect("recording poisoned")
                .push(data.to_string());
        }
    }

    impl Recording {
        fn all(&self) -> String {
            self.said.lock().expect("recording poisoned").join("\n")
        }

        fn qrs(&self) -> Vec<String> {
            self.qr.lock().expect("recording poisoned").clone()
        }
    }

    /// A world that records what was touched and never reaches a server.
    struct World2 {
        logged_in: bool,
        auth_expired: bool,
        logins: AtomicUsize,
        setups: AtomicUsize,
        saves: AtomicUsize,
        reloads: AtomicUsize,
    }

    impl World2 {
        fn new(logged_in: bool, auth_expired: bool) -> Arc<Self> {
            Arc::new(Self {
                logged_in,
                auth_expired,
                logins: AtomicUsize::new(0),
                setups: AtomicUsize::new(0),
                saves: AtomicUsize::new(0),
                reloads: AtomicUsize::new(0),
            })
        }

        fn world(self: &Arc<Self>) -> World {
            let me = self.clone();
            let login = {
                let me = me.clone();
                Arc::new(move |say: &dyn Say| {
                    me.logins.fetch_add(1, Ordering::SeqCst);
                    say.say("用手机扫码，或在浏览器里打开：");
                    Ok(())
                })
            };
            let setup = {
                let me = me.clone();
                Arc::new(move |config: atomcode_config::config::Config| {
                    me.setups.fetch_add(1, Ordering::SeqCst);
                    Ok((config, report_with(me.auth_expired)))
                })
            };
            let save = {
                let me = me.clone();
                Arc::new(
                    move |_: &atomcode_config::config::Config,
                          _: &atomcode_codingplan::SetupReport| {
                        me.saves.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    },
                )
            };
            let reload = {
                let me = me.clone();
                Arc::new(move |_: &dyn Say| {
                    me.reloads.fetch_add(1, Ordering::SeqCst);
                })
            };
            World {
                logged_in: self.logged_in,
                load: Arc::new(atomcode_config::config::Config::default),
                login,
                setup,
                save,
                reload,
            }
        }
    }

    /// A report whose steps all got through — what `should_persist_config`
    /// reads.
    fn report_with(auth_expired: bool) -> atomcode_codingplan::SetupReport {
        atomcode_codingplan::SetupReport {
            login: atomcode_codingplan::StepResult::Skipped("already logged in".into()),
            claim: atomcode_codingplan::StepResult::Ok(atomcode_codingplan::setup::ClaimInfo {
                message: "Pro 生效".into(),
                duplicate: false,
                plan_type: atomcode_codingplan::PlanType::Pro,
            }),
            claim_attempts: Vec::new(),
            models: atomcode_codingplan::StepResult::Skipped("nothing to change".into()),
            status: atomcode_codingplan::StepResult::Skipped("nothing to change".into()),
            auth_expired,
        }
    }

    /// A front end that does nothing but exists, so the flow has a sink.
    struct Nowhere;

    #[async_trait]
    impl UserInterface for Nowhere {
        fn describe(&self) -> String {
            "nowhere".into()
        }
        async fn run(&self, _ctx: &Context, _initial: Option<String>) -> Result<(), String> {
            Ok(())
        }
    }

    fn sink() -> Arc<dyn UserInterface> {
        Arc::new(Nowhere)
    }

    /// **The bug this command had.** `/logout` then `/login` said "AtomGit
    /// gateway requires login — run `/login` first": the shipped `/login` only
    /// re-read configuration, so it never asked anyone to sign in. Not signed
    /// in is exactly when the prompt must appear.
    #[test]
    fn not_being_signed_in_is_what_opens_the_login() {
        let world = World2::new(false, false);
        let ui = sink();

        run_login_flow_with(&world.world(), &ui, &|| {}, None);

        assert_eq!(
            world.logins.load(Ordering::SeqCst),
            1,
            "signed out, the flow signs in"
        );
    }

    /// **Signed in, don't ask again** — but do refresh what the account is
    /// entitled to, which is why a person runs `/login` a second time.
    #[test]
    fn being_signed_in_skips_the_login_and_still_runs_setup() {
        let world = World2::new(true, false);
        let ui = sink();

        run_login_flow_with(&world.world(), &ui, &|| {}, None);

        assert_eq!(
            world.logins.load(Ordering::SeqCst),
            0,
            "already signed in, no second prompt"
        );
        assert_eq!(
            world.setups.load(Ordering::SeqCst),
            1,
            "and the entitlement refresh runs — that is what /login is for here"
        );
    }

    /// A server that disowned a locally-unexpired token: one more OAuth, one
    /// more setup. Exactly one, not a loop.
    #[test]
    fn a_disowned_token_is_replaced_once_and_setup_rerun() {
        let world = World2::new(true, true);
        let ui = sink();

        run_login_flow_with(&world.world(), &ui, &|| {}, None);

        assert_eq!(world.logins.load(Ordering::SeqCst), 1, "one re-login");
        assert_eq!(
            world.setups.load(Ordering::SeqCst),
            2,
            "and setup runs again against the fresh token"
        );
    }

    /// **The report goes into the conversation, line by line.**
    ///
    /// The screen it was first written for held it in a modal body, which is
    /// both a frame the person has to read before it closes and — because a
    /// wizard body is a *list of lines* and one string with newlines in it is
    /// not — a single row that ran past the border. tuix never did either: the
    /// report was scrollback, like any other command's output.
    #[test]
    fn the_report_is_said_into_the_conversation_not_held_in_a_frame() {
        // Asserted in English, because the lines it looks for are the setup
        // report's English ones. The crate's tests otherwise assert in Chinese
        // (`_tests_assert_in_chinese`), so this one says which language it
        // means and puts the other back when it is done.
        let _guard = atomcode_config::i18n::test_lock();
        atomcode_config::i18n::set_locale(atomcode_config::locale::Locale::En);

        let world = World2::new(true, false);
        let recorder = Arc::new(Recording::default());
        run_login_flow_with(&world.world(), &sink_with(recorder.clone()), &|| {}, None);

        let said = recorder.all();
        assert!(
            said.contains("already logged in"),
            "the report reached the conversation: {said}"
        );
        assert!(
            said.contains("CodingPlan claimed"),
            "and its other lines did too — it arrived as a report, not a row: {said}"
        );
        assert!(
            said.contains('\n'),
            "with breaks between the lines, the way a report reads: {said:?}"
        );
    }

    #[test]
    fn login_qr_is_a_picture_and_the_url_remains_text() {
        let recorder = Recording::default();
        let url = "https://acs.atomgit.com/s/example";

        show_login_chrome(&recorder, url);

        assert_eq!(recorder.qrs(), [url]);
        let said = recorder.all();
        assert!(
            said.contains(url),
            "the fallback URL remains readable: {said}"
        );
        assert!(
            !said.contains(['▀', '▄', '█', '#']),
            "QR modules must not pass through ordinary text glyph fallback: {said}"
        );
    }

    /// A sink that records, wearing the front end the flow asks for.
    fn sink_with(recorder: Arc<Recording>) -> Arc<dyn UserInterface> {
        Arc::new(RecorderFront(recorder))
    }

    struct RecorderFront(Arc<Recording>);

    #[async_trait]
    impl UserInterface for RecorderFront {
        fn describe(&self) -> String {
            "recording".into()
        }
        async fn run(&self, _ctx: &Context, _initial: Option<String>) -> Result<(), String> {
            Ok(())
        }
        fn say(&self, text: &str) {
            self.0.say(text);
        }
        fn show_qr(&self, data: &str) {
            self.0.show_qr(data);
        }
    }

    /// The write and the reload wait for setup to get through.
    #[test]
    fn the_write_and_the_reload_wait_for_setup_to_get_through() {
        let world = World2::new(true, false);
        let ui = sink();
        let order = Arc::new(AtomicUsize::new(0));
        let saved_at = Arc::new(AtomicUsize::new(0));
        let reloaded_at = Arc::new(AtomicUsize::new(0));

        let mut w = world.world();
        let inner_save = w.save.clone();
        let step = order.clone();
        let at = saved_at.clone();
        w.save = Arc::new(move |config, report| {
            let n = step.fetch_add(1, Ordering::SeqCst);
            at.store(n, Ordering::SeqCst);
            inner_save(config, report)
        });
        let inner_reload = w.reload.clone();
        let step = order.clone();
        let at = reloaded_at.clone();
        w.reload = Arc::new(move |say| {
            let n = step.fetch_add(1, Ordering::SeqCst);
            at.store(n, Ordering::SeqCst);
            inner_reload(say)
        });

        run_login_flow_with(&w, &ui, &|| {}, None);

        assert_eq!(world.saves.load(Ordering::SeqCst), 1);
        assert_eq!(world.reloads.load(Ordering::SeqCst), 1);
        assert!(
            saved_at.load(Ordering::SeqCst) < reloaded_at.load(Ordering::SeqCst),
            "the write comes before the reload, not instead of it"
        );
    }
}

#[cfg(test)]
mod credential_tests {
    use super::*;

    /// **A login that does not reach the disk is not a login.**
    ///
    /// `LoginSession::finish` exchanges the code and hands an `AuthInfo` back;
    /// writing it is a separate step, and skipping it is silent — nothing errors,
    /// the process simply has credentials nobody else can see. What that looked
    /// like in practice: `/login` said it succeeded, `is_logged_in()` still said
    /// no, and codingplan's setup ran its own login — the stdout-driven one —
    /// printing an English URL banner onto the frame, past the border.
    #[test]
    #[serial_test::serial(atomcode_home)]
    fn a_finished_login_reaches_the_disk() {
        let home = tempfile::tempdir().expect("tempdir");
        std::env::set_var("ATOMCODE_HOME", home.path());

        assert!(
            !atomcode_auth::is_logged_in(atomcode_coding::config::product_dirs_from_env().user()),
            "nothing stored to begin with"
        );

        let auth = atomcode_auth::AuthInfo {
            access_token: "token".into(),
            refresh_token: Some("refresh".into()),
            token_type: "Bearer".into(),
            expires_in: Some(3600),
            created_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
            user: atomcode_auth::UserInfo {
                id: "1".into(),
                username: "someone".into(),
                name: Some("Some One".into()),
                email: Some("someone@example.com".into()),
                avatar_url: None,
            },
        };

        keep_credentials(&auth).expect("the credentials land");

        assert!(
            atomcode_auth::is_logged_in(atomcode_coding::config::product_dirs_from_env().user()),
            "after the save, the process sees the login — this is the answer \
             `step_login` reads, and answering no is what sent it to the \
             stdout-driven login"
        );
        assert!(
            atomcode_auth::auth_file_path(atomcode_coding::config::product_dirs_from_env().user())
                .is_file(),
            "there is a file"
        );
    }
}
