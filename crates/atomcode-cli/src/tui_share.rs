//! 把当前终端会话共享出去:浏览器(`/webui`)、手机(`/app`)、以及只挂不开的 `/sync`。
//!
//! 共享的意思是**同一个会话**:浏览器里看到的不是另一段对话,是这一段;在那边打字
//! 也是这一段往下走。做法是把这个 runtime 挂进 daemon 的 live hub(经典界面里
//! `attach_live_runtime` 做的同一件事),网页端连的是同一个 hub。
//!
//! **为什么在 cli**:hub 是 daemon 的东西,屏幕不认识 daemon(`docs/adr/0022` §3)。
//! 屏幕只说「挂上 / 摘下 / 开浏览器」。
//!
//! **四个接点**,少一个网页那边就看不全:
//! 1. **挂上**:把 runtime 的句柄交给 hub,它由此能把网页发来的话派进来;
//! 2. **事件**:runtime 每条事件都推给 hub,网页照它画(`crate::host` 的那趟循环);
//! 3. **本地输入回显**:终端里打的字,网页端是从 hub 的「输入被接受」那条事实看到的
//!    ——不告诉它,网页上就只见回答不见问题;
//! 4. **那一端请这块屏幕跑一条命令**:`/status`、`/cost` 这些答案只有屏幕这一侧有,
//!    而手机上起一个 `/goal` 然后把手机放下,是那一端真正要的唯一一件有状态的事。
//!    准不准跑归屏幕(`atomcode_tui::remote`),这里只是线。
//!
//! **挂着的东西是一个,不是每块屏幕一个**:hub 一次只绑一个 runtime,所以绑定放在
//! 这里的静态槽里,`/webui`、`/app`、`/sync` 共用它(经典界面同样如此)。

use atomcode_i18n::product::{t as pt, Msg as PMsg};
use atomcode_i18n::screen::{t as tr, Msg as SMsg};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use atomcode_coding::{CodingRuntimeEvent, CodingRuntimeHandle, SequencedRuntimeEvent, UserInput};
use atomcode_daemon::{live_hub::LiveBinding, WebuiPort};

/// 活着的那个 runtime,照共享要用的样子。
///
/// 定义随宿主实现搬到了 `atomcode-runtime-host`——daemon 也要实现它,而它不能
/// 依赖 CLI。这里只转发,共享层的调用点不变。
///
/// 由 `crate::host::connect` 在接上时交过来:句柄不在宿主契约里(它是产品的东西),
/// 而共享要的正是它——hub 拿着它才能把网页发来的话派进来。会话 id 要**每次现问**,
/// 不能记下来:`/clear`、`/resume` 都会换会话,记住的那个共享出去就是另一段对话。
pub use atomcode_runtime_host::Live;

fn live() -> &'static Mutex<Option<Arc<dyn Live>>> {
    static LIVE: OnceLock<Mutex<Option<Arc<dyn Live>>>> = OnceLock::new();
    LIVE.get_or_init(|| Mutex::new(None))
}

/// 接上时把它交过来。
pub fn remember(what: Arc<dyn Live>) {
    *live().lock().expect("live poisoned") = Some(what);
}

/// Called under the background owner's slot-operation lock, before changing
/// slots. Publication shares this lock: events after the captured watermark
/// cannot be lost or attributed to the previous runtime.
pub fn follow_with<T>(next: Arc<dyn Live>, commit: impl FnOnce() -> T) -> Result<T, String> {
    let mut guard = bound().lock().expect("binding poisoned");
    if let Some(previous) = guard.as_ref() {
        let handle = next.handle();
        let view = handle.live_view().map_err(|error| error.to_string())?;
        let mode = view.mode;
        let (provider, fingerprint) = next.provider_info()?;
        let mut committed = None;
        let binding = atomcode_daemon::native_live::replace_embedded_live_view(
            previous,
            view,
            provider,
            fingerprint,
            Arc::new(handle),
            || {
                committed = Some(commit());
                remember(next);
                SESSION_EPOCH.fetch_add(1, Ordering::SeqCst);
            },
        )
        .map_err(|error| error.to_string())?;
        *guard = Some(binding);
        atomcode_daemon::live_set_mode(mode);
        Ok(committed.expect("successful handover committed the driver"))
    } else {
        let committed = commit();
        remember(next);
        Ok(committed)
    }
}

/// 当前挂着的那个绑定。
fn bound() -> &'static Mutex<Option<LiveBinding>> {
    static BOUND: OnceLock<Mutex<Option<LiveBinding>>> = OnceLock::new();
    BOUND.get_or_init(|| Mutex::new(None))
}

/// 现在共享着吗。
pub fn sharing() -> bool {
    bound().lock().expect("binding poisoned").is_some()
}

/// 把这个 runtime 挂进 hub。已经挂着就当做成了——`/webui` 与 `/app` 各自都要确保
/// 挂上,而它们可能先后被敲。
pub async fn attach(config_path: &std::path::Path) -> Result<(), String> {
    if attach_if_configured(config_path)? {
        Ok(())
    } else {
        Err(tr(SMsg::ShareNoModel).into_owned())
    }
}

/// Returns false when there is no model selection to share.
fn attach_if_configured(config_path: &std::path::Path) -> Result<bool, String> {
    if sharing() {
        return Ok(true);
    }
    let config =
        crate::webui_relay::load_config(config_path, false).map_err(|error| error.to_string())?;
    attach_configured(&config).map(|attachment| attachment.is_some())
}

enum Attachment {
    AlreadyShared,
    NewlyShared(LiveBinding),
}

fn attach_configured(
    config: &atomcode_config::config::Config,
) -> Result<Option<Attachment>, String> {
    if sharing() {
        return Ok(Some(Attachment::AlreadyShared));
    }
    let (selection, _model) = resolved_selection(config);
    if selection.is_empty() {
        return Ok(None);
    }
    let fingerprint = atomcode_daemon::native_live::provider_fingerprint(config, &selection)?;
    let binding = {
        // Publication takes the same lock. Anything already represented by the
        // captured view is rejected by the hub's sequence watermark; newer
        // events cannot fall into the gap before this binding is installed.
        let mut bound = bound().lock().expect("binding poisoned");
        if bound.is_some() {
            return Ok(Some(Attachment::AlreadyShared));
        }
        // A foreground transition may have happened while configuration was
        // being read. Capture the current runtime under the handover lock.
        let live = live()
            .lock()
            .expect("live poisoned")
            .clone()
            .ok_or_else(|| tr(SMsg::HostUnavailable).into_owned())?;
        let handle = live.handle();
        let view = handle.live_view().map_err(|error| error.to_string())?;
        let mode = view.mode;
        let binding = atomcode_daemon::native_live::register_embedded_live_view(
            view,
            selection,
            fingerprint,
            Arc::new(handle.clone()),
        )
        .map_err(|error| error.to_string())?;
        *bound = Some(binding.clone());
        atomcode_daemon::live_set_mode(mode);
        // Keep sink and pump registration under the binding lock too: a detach
        // must not complete and then have this attach resurrect its command sink.
        // 第四个接点:那一端从现在起可以请这块屏幕跑一条命令。注册要在挂上之后
        // ——`unregister_embedded_runtime` 会把这个槽清掉,先注册就白注册了。
        let mut asked = atomcode_daemon::native_live::register_remote_command_sink();
        let relay = relayed().0.clone();
        let pump = tokio::spawn(async move {
            while let Some(line) = asked.recv().await {
                if relay.send(line).is_err() {
                    break;
                }
            }
        });
        if let Some(old) = relay_pump().lock().expect("pump poisoned").replace(pump) {
            old.abort();
        }
        binding
    };
    Ok(Some(Attachment::NewlyShared(binding)))
}

/// 摘下来。没挂着返回 `false`——`/sync off` 要能说出「本来就没共享」。
pub fn detach() -> Result<bool, String> {
    detach_binding(None)
}

fn detach_binding(expected: Option<&LiveBinding>) -> Result<bool, String> {
    // Publication and attach use this same lock. Keep the local binding until
    // the hub has revoked it, so failure cannot strand a still-bound hub with
    // no event forwarding (and a permanently active turn flag).
    let mut guard = bound().lock().expect("binding poisoned");
    let Some(binding) = guard.as_ref() else {
        return Ok(false);
    };
    if expected.is_some_and(|expected| {
        (binding.id, binding.generation) != (expected.id, expected.generation)
    }) {
        return Ok(false);
    }
    atomcode_daemon::native_live::unregister_embedded_runtime(binding)
        .map_err(|error| error.to_string())?;
    *guard = None;
    if let Some(pump) = relay_pump().lock().expect("pump poisoned").take() {
        pump.abort();
    }
    Ok(true)
}

/// 那一端问过来的命令,转成屏幕认得的形状。
///
/// **为什么中间要隔一层自己的通道**:daemon 那个槽是「谁最后注册谁收」,而它在
/// `attach` 的时候才有;屏幕的缝却是启动时就要填好的——那时还没人共享。所以这里
/// 常驻一条通道交给屏幕,`attach` 再把 daemon 那一侧的收件口泵进来,`detach` 收掉。
fn relayed() -> &'static (
    tokio::sync::mpsc::UnboundedSender<String>,
    Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<String>>>,
) {
    static RELAYED: OnceLock<(
        tokio::sync::mpsc::UnboundedSender<String>,
        Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<String>>>,
    )> = OnceLock::new();
    RELAYED.get_or_init(|| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (tx, Mutex::new(Some(rx)))
    })
}

/// 把 daemon 那一侧的收件口泵进上面那条通道的任务。`detach` 收掉它。
fn relay_pump() -> &'static Mutex<Option<tokio::task::JoinHandle<()>>> {
    static PUMP: OnceLock<Mutex<Option<tokio::task::JoinHandle<()>>>> = OnceLock::new();
    PUMP.get_or_init(|| Mutex::new(None))
}

/// 屏幕那一侧的缝:等下一条,以及把跑完的话回给问的那一端。
struct FarEnd {
    asked: tokio::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<String>>>,
}

#[async_trait::async_trait]
impl atomcode_tui::remote::Remote for FarEnd {
    async fn next(&self) -> Option<String> {
        let mut guard = self.asked.lock().await;
        // 收件口只有一个,而这条缝只会被那一趟泵调用——拿不到就说明没有第二个
        // 问题会来了,而不是「这次没有」。
        let receiver = guard.as_mut()?;
        let line = receiver.recv().await;
        if line.is_none() {
            *guard = None;
        }
        line
    }
    fn said(&self, text: String) {
        let _ = atomcode_daemon::native_live::publish_command_output(text);
    }
}

/// runtime 的一条事件,推给网页端。没挂着就什么也不做。
///
/// 迟到的事件(hub 已经换了绑定)按「过期」丢掉,不当错误:那是另一个 runtime 的
/// 事了,而这趟循环还在收着上一个的尾巴。
pub fn publish(event: &SequencedRuntimeEvent) {
    publish_inner(None, event);
}

pub fn publish_from(runtime_id: usize, event: &SequencedRuntimeEvent) {
    publish_inner(Some(runtime_id), event);
}

fn publish_inner(runtime_id: Option<usize>, event: &SequencedRuntimeEvent) {
    let guard = bound().lock().expect("binding poisoned");
    let Some(binding) = guard.as_ref() else {
        return;
    };
    if runtime_id.is_some_and(|id| {
        live()
            .lock()
            .expect("live poisoned")
            .as_ref()
            .is_none_or(|live| live.runtime_id() != id)
    }) {
        return;
    }
    if atomcode_daemon::native_live::publish(binding, event.clone()).is_err() {
        // Bootstrap already includes these delayed events. Their side effects
        // must be deduplicated too: an old SessionChanged must not schedule a
        // snapshot handover using the replacement session's live handle.
        return;
    }
    if let CodingRuntimeEvent::ModeChanged { mode } = &event.event {
        atomcode_daemon::live_set_mode(*mode);
    }
    // 换了会话(`/clear`、`/resume`、`/cd`):hub 收到这条就把手上的快照作废,等
    // 新会话的快照交上来 —— 在那之前网页端连不上、发的话一律被拒。经典界面换完
    // 会话自己交;这块屏幕原先不交,于是 hub 一直等到下一个终端回合跑完。
    if let CodingRuntimeEvent::SessionChanged(changed) = &event.event {
        let session = changed
            .session_id
            .clone()
            .unwrap_or_else(|| binding.session_id.clone());
        if session != binding.session_id || changed.working_dir != binding.working_dir {
            let epoch = SESSION_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
            let handle = live().lock().expect("live poisoned").clone();
            if let Some(handle) = handle.map(|live| live.handle()) {
                tokio::spawn(hand_over_snapshot(
                    epoch,
                    binding.id,
                    handle,
                    session,
                    changed.working_dir.clone(),
                ));
            }
        }
    }
    // 一个回合开始了:还在路上的那份快照是回合之前取的,交上去会把 hub 刚记下的
    // 这一回合(进行中、等着答的问询)一并清掉。不交了 —— 回合结束时 hub 拿回合末的
    // 快照自己补上,和它在终端回合后自愈是同一条路。
    if matches!(
        &event.event,
        CodingRuntimeEvent::Agent(atomcode_kernel::event::AgentEvent::TurnStarted { .. })
            | CodingRuntimeEvent::Request(_)
    ) {
        SESSION_EPOCH.fetch_add(1, Ordering::SeqCst);
    }
}

/// 第几次换会话(回合开始也算一次)。交快照的那一趟回来时若已经又变过,它手里的
/// 已经不是 hub 该要的那份,不交 —— 交了就把 hub 拨回到旧会话上,或清掉一个正在
/// 跑的回合。
static SESSION_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 取新会话的快照交给 hub,并换上它交回来的绑定。
///
/// 交不上就留在原样:hub 继续等,终端下一个回合跑完时它自己补上。记一笔,否则网页端
/// 连不上的那段时间里没有任何痕迹。
async fn hand_over_snapshot(
    epoch: u64,
    binding_id: u64,
    handle: CodingRuntimeHandle,
    session: String,
    working_dir: std::path::PathBuf,
) {
    let snapshot = match handle.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::warn!(%error, "live share: no snapshot for the new session");
            return;
        }
    };
    let mut guard = bound().lock().expect("binding poisoned");
    if SESSION_EPOCH.load(Ordering::SeqCst) != epoch {
        return;
    }
    // 中途 `/sync off` 又挂上了:这一趟属于上一个绑定。
    let Some(binding) = guard.as_ref().filter(|binding| binding.id == binding_id) else {
        return;
    };
    match atomcode_daemon::native_live::commit_runtime_snapshot(
        binding,
        session,
        working_dir,
        (*snapshot).clone(),
    ) {
        Ok(next) => *guard = Some(next),
        Err(error) => {
            tracing::warn!(?error, "live share: the new session's snapshot was refused");
        }
    }
}

/// 模式换了,远端的徽标跟着换。没共享就什么也不做。
pub fn mode_changed(mode: atomcode_coding::RuntimeMode) {
    if !sharing() {
        return;
    }
    atomcode_daemon::live_set_mode(mode);
}

/// 终端里打的这句话,让网页端也看见。
pub fn echo_local_input(input: &UserInput) {
    if !sharing() {
        return;
    }
    let _ = atomcode_daemon::native_live::accept_local_input(input.clone());
}

/// 当前该用哪个模型选择(与经典界面同一条解析边界)。
fn resolved_selection(config: &atomcode_config::config::Config) -> (String, String) {
    if let Ok(resolved) = config.resolve_model(None) {
        return (resolved.selection_id, resolved.model);
    }
    let mut ids: Vec<String> = config.logical_models().into_keys().collect();
    ids.sort();
    ids.into_iter()
        .find_map(|id| {
            config
                .resolve_model(Some(&id))
                .ok()
                .map(|resolved| (resolved.selection_id, resolved.model))
        })
        .unwrap_or_default()
}

// ---- 给手机:中继 + 配对链接 ----------------------------------------------

// /app stop and sign-out also invalidate a pairing still downloading its
// binary. The daemon owns one App server, so serialize its bind and handoff.
static PHONE_START: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static PHONE: Mutex<PhoneRelay> = Mutex::new(PhoneRelay {
    generation: 0,
    child: None,
});

struct PhoneRelay {
    generation: u64,
    child: Option<tokio::process::Child>,
}

impl PhoneRelay {
    fn stop(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        // The child is always spawned with kill_on_drop.
        let killed = self.child.take().is_some();
        atomcode_daemon::stop_app_server() || killed
    }

    fn check(&self, generation: u64) -> Result<(), String> {
        if self.generation == generation {
            Ok(())
        } else {
            Err(pt(PMsg::RelayStartCancelled).into_owned())
        }
    }
}

/// 中继地址推出两样:拨号用的 ws、手机用的 https 根。与经典界面同一套推法。
pub(crate) fn relay_urls(base: &str) -> (String, String) {
    let trimmed = base.trim().trim_end_matches('/');
    let https_base = if let Some(rest) = trimmed.strip_prefix("wss://") {
        format!("https://{}", rest.trim_end_matches("/ws/daemon"))
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        format!("http://{}", rest.trim_end_matches("/ws/daemon"))
    } else {
        trimmed.to_string()
    };
    let ws = if let Some(rest) = https_base.strip_prefix("https://") {
        format!("wss://{rest}/ws/daemon")
    } else if let Some(rest) = https_base.strip_prefix("http://") {
        format!("ws://{rest}/ws/daemon")
    } else {
        format!("wss://{https_base}/ws/daemon")
    };
    (ws, https_base)
}

/// URL 里放得下的写法。手机扫到的是这串,所以编码错一个字节就配不上对。
pub(crate) fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// 手机扫的那串。
pub(crate) fn pair_uri(https_base: &str, token: &str, machine: Option<&str>) -> String {
    let machine = machine
        .map(|name| format!("&m={}", escaped(name)))
        .unwrap_or_default();
    format!(
        "atomcode-link://pair?r={}&t={token}{machine}",
        escaped(https_base)
    )
}

/// 起 App 那一侧:本机 server + 中继客户端,返回手机要扫的那串。
async fn start_for_phone(config_path: &std::path::Path) -> Result<String, String> {
    if !atomcode_config::endpoints::relay_enabled() {
        return Err(tr(SMsg::AppRelayDisabled).into_owned());
    }
    // 先把旧的收掉:两个中继客户端连同一个 token,手机连上的是哪一个说不准。
    let generation = {
        let mut phone = PHONE.lock().expect("relay child poisoned");
        phone.stop();
        phone.generation
    };
    let binary = crate::relay::ensure_relay_client_bin().await?;
    let _serial = PHONE_START.lock().await;
    PHONE
        .lock()
        .expect("relay child poisoned")
        .check(generation)?;
    let signed_in = atomcode_auth::oauth::get_stored_auth(
        atomcode_coding::config::product_dirs_from_env().user(),
    );
    let (_host, port) = atomcode_daemon::ensure_app_server(
        "127.0.0.1",
        atomcode_daemon::APP_DEFAULT_PORT,
        signed_in.as_ref().map(|auth| auth.user.id.clone()),
    )
    .await?;
    let token = match &signed_in {
        Some(auth) => format!("{}.{}", auth.user.id, uuid::Uuid::new_v4().simple()),
        None => format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ),
    };
    let (ws, https_base) = relay_urls(atomcode_config::endpoints::relay_url());
    let machine = std::env::var("HOSTNAME")
        .ok()
        .filter(|name| !name.is_empty());
    let mut command =
        crate::relay::relay_command(&binary, &ws, &token, &format!("http://127.0.0.1:{port}"));
    let log = crate::relay::capture_relay_output(&mut command, "app");
    if let Some(name) = &machine {
        command.arg("--machine-name").arg(name);
    }
    {
        let mut phone = PHONE.lock().expect("relay child poisoned");
        // Stop may have raced the asynchronous bind. No newer start can
        // install a server while we hold PHONE_START.
        if let Err(error) = phone.check(generation) {
            atomcode_daemon::stop_app_server();
            return Err(error);
        }
        phone.child = Some(command.spawn().map_err(|error| {
            atomcode_daemon::stop_app_server();
            tr(SMsg::AppRelayNotStarted {
                error: &error.to_string(),
                path: &binary,
            })
            .into_owned()
        })?);
    }
    finish_phone_pairing(generation, log.as_ref(), config_path).await?;
    Ok(pair_uri(&https_base, &token, machine.as_deref()))
}

/// A loader error can follow a successful spawn. Stop this launch on early
/// exit, failed attachment or cancellation, without touching a replacement.
async fn finish_phone_pairing(
    generation: u64,
    log: Option<&crate::relay::RelayLog>,
    config_path: &std::path::Path,
) -> Result<(), String> {
    struct Pending(Option<u64>);
    impl Drop for Pending {
        fn drop(&mut self) {
            let Some(generation) = self.0 else { return };
            let mut phone = PHONE.lock().expect("relay child poisoned");
            if phone.generation == generation {
                phone.stop();
            }
        }
    }

    let mut pending = Pending(Some(generation));
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    let mut phone = PHONE.lock().expect("relay child poisoned");
    phone.check(generation)?;
    let child = phone
        .child
        .as_mut()
        .ok_or_else(|| pt(PMsg::RelayStartCancelled).into_owned())?;
    crate::relay::check_relay_running(child, log)?;
    // Publish the attachment under the same lock as stop, so sign-out cannot
    // detach the hub and then have this operation republish it.
    if !attach_if_configured(config_path)? {
        return Err(tr(SMsg::ShareNoModel).into_owned());
    }
    // This pairing is now owned by /app stop and PhoneRelayGuard.
    pending.0 = None;
    Ok(())
}

/// 进程退出时收掉手机中继子进程。
///
/// 子进程挂在静态槽里,而静态槽从不析构:`kill_on_drop` 在那里不会生效,
/// 不收的话它在本进程退出后成了孤儿,还连着 App 端口——下一个占到这个端口的
/// atomcode 就被这个旧配对的手机连上了。
pub struct PhoneRelayGuard;
impl Drop for PhoneRelayGuard {
    fn drop(&mut self) {
        stop_for_phone();
    }
}

/// 收掉中继客户端和 App server。返回是否真有东西被收掉。
fn stop_for_phone() -> bool {
    PHONE.lock().expect("relay child poisoned").stop()
}

/// 不再把这个会话给任何人看:收掉配对的手机,并从 hub 上摘下来。
///
/// 存在的理由是登出(`HostCommand::SignOut`)。共享是「谁能看到这个会话」,凭据是
/// 「我是谁」——登出只删后者,就会出现「我登出了」和「手机上还看得见这段对话」
/// 同时为真。
///
/// **收的是这个会话,不是 webui server**。摘下绑定之后,浏览器那边就没有这个会话
/// 可看了;而那个 server 可能是人自己起来当服务用的,也可能正服务着别的东西——
/// 登出不该顺手关掉它。要关有 `/webui stop`。手机那半不同:中继子进程与这一次
/// 配对是一一对应的,所以连它一起收。
///
/// **一步都不许失败终止**:登出不能因为收不掉一个中继子进程而办不成。每一步都
/// 尽力做完,返回是否真有东西被收掉。
pub fn stop_all_sharing() -> bool {
    let phone = stop_for_phone();
    let webui = crate::webui_relay::stop();
    let bound = detach().unwrap_or(false);
    phone || webui || bound
}

// ---- 命令 -------------------------------------------------------------------

/// 行的名字。
pub const ROW: &str = "tui-share";

/// 配对屏关掉时派发的那行命令。
///
/// **没人手打它**,它是向导的落点:向导关的时候交回来的是一行命令
/// (`tui_onboarding::FINISHED` 是同一回事),派发按命令名找它归哪一行——没登记,
/// 人看到的就是「没有 /app-paired 这条命令」。所以它必须同时出现在
/// [`ShareCommands::hidden`] 和 `run` 的分支里,而 [`pairing_overlay`] 用这个名字
/// 收尾。
const PAIRED: &str = "app-paired";

pub fn row_layer() -> String {
    format!("[[insert]]\nname = \"{ROW}\"\n")
}

/// 挂上 `/webui`、`/sync`、`/desktop`。
pub struct ShareRow {
    pub festive: Option<String>,
    pub config_path: std::path::PathBuf,
}

#[async_trait::async_trait]
impl atomcode_plexus::Plugin for ShareRow {
    fn name(&self) -> &'static str {
        ROW
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tui-commands"]
    }
    fn provides(&self) -> &'static [&'static str] {
        &["tui-remote"]
    }
    fn description(&self) -> &'static str {
        "sharing this terminal session: the browser, the desktop app, and the commands they ask it to run"
    }
    async fn apply(
        &self,
        ctx: &atomcode_plexus::Context,
        _config: &serde_json::Value,
    ) -> Result<(), String> {
        let commands = ctx
            .require::<atomcode_tui::plugin::CommandsSvc>()
            .map_err(|e| e.to_string())?;
        commands.add(Arc::new(ShareCommands {
            festive: self.festive.clone(),
            config_path: self.config_path.clone(),
        }))?;
        // 填在这里而不是 `attach` 里:屏幕的循环启动时就要取这条缝,而那时
        // 还没人共享。挂上之前它只是等着,等不到任何东西——正确的答案。
        let _ = ctx
            .provide::<atomcode_tui::plugin::RemoteSvc>(Arc::new(FarEnd {
                asked: tokio::sync::Mutex::new(relayed().1.lock().expect("relay poisoned").take()),
            }))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

struct ShareCommands {
    festive: Option<String>,
    config_path: std::path::PathBuf,
}

#[async_trait::async_trait]
impl atomcode_tui::command::CommandSet for ShareCommands {
    fn id(&self) -> &'static str {
        ROW
    }

    fn commands(&self) -> Vec<atomcode_tui::command::Command> {
        use atomcode_tui::command::{Category, Command};
        [
            Command::said_taking("webui", tr(SMsg::WebuiTakes), tr(SMsg::CmdAboutWebui)),
            Command::said_taking("sync", tr(SMsg::SyncTakes), tr(SMsg::CmdAboutSync)),
            Command::said_taking("app", tr(SMsg::AppTakes), tr(SMsg::CmdAboutApp)),
            Command::said("desktop", tr(SMsg::CmdAboutDesktop)),
        ]
        .map(|command| command.with_category(Category::Devices))
        .into()
    }

    /// 配对屏关掉时交回来的那一行;见 [`PAIRED`]。
    fn hidden(&self) -> Vec<atomcode_tui::command::Command> {
        use atomcode_tui::command::Command;
        vec![Command::said(PAIRED, tr(SMsg::CmdAboutAppPaired))]
    }

    async fn run(
        &self,
        name: &str,
        args: &str,
        ctx: &atomcode_plexus::Context,
    ) -> atomcode_tui::command::Outcome {
        use atomcode_tui::command::Outcome;
        let args = args.trim();
        match name {
            "desktop" => Outcome::Said(open_desktop().await),
            "sync" if args == "off" => match detach() {
                Ok(true) => Outcome::Said(tr(SMsg::ShareStopped).into_owned()),
                Ok(false) => Outcome::Said(tr(SMsg::ShareWasNotOn).into_owned()),
                Err(why) => Outcome::Refused(why),
            },
            "sync" => match attach(&self.config_path).await {
                Ok(()) => Outcome::Said(tr(SMsg::ShareStarted).into_owned()),
                Err(why) => Outcome::Refused(why),
            },
            "app" if args == "stop" => {
                let stopped = stop_for_phone();
                if let Err(why) = detach() {
                    return Outcome::Refused(why);
                }
                Outcome::Said(
                    match stopped {
                        true => tr(SMsg::AppStopped),
                        false => tr(SMsg::AppWasNotOn),
                    }
                    .into_owned(),
                )
            }
            "app" => match start_for_phone(&self.config_path).await {
                Ok(uri) => Outcome::Open(pairing_overlay(uri)),
                Err(why) => Outcome::Refused(why),
            },
            "webui" if args == "stop" => {
                crate::webui_relay::stop();
                let said = atomcode_daemon::stop_server();
                match detach() {
                    Ok(_) => Outcome::Said(said),
                    Err(why) => Outcome::Refused(why),
                }
            }
            "webui" => {
                let setup = args == "setup";
                let (config, setup_warning) =
                    match crate::webui_relay::load_config(&self.config_path, false) {
                        Ok(config) => (config, None),
                        Err(error) if setup => (Default::default(), Some(error.to_string())),
                        Err(error) => return Outcome::Refused(error.to_string()),
                    };
                let options = match webui_options(if setup { "" } else { args }, &config.webui) {
                    Ok(options) => options,
                    Err(why) => return Outcome::Refused(why),
                };
                // Bind before opening the browser when a session can be shared.
                // The standalone UI can configure providers before that point.
                let attachment = if setup {
                    None
                } else {
                    match attach_configured(&config) {
                        Ok(attached) => attached,
                        Err(why) => return Outcome::Refused(why),
                    }
                };
                let sync = attachment.is_some();
                let mut launched = crate::webui_relay::launch(
                    &options.host,
                    options.port,
                    atomcode_daemon::WebuiPage::new(sync, self.festive.as_deref()),
                    options.open_browser,
                    options.remote,
                )
                .await;
                if launched.relay_target.is_none() {
                    if let Some(Attachment::NewlyShared(binding)) = attachment {
                        if let Err(error) = detach_binding(Some(&binding)) {
                            launched.message.push_str(
                                &pt(PMsg::CliFailedStopSessionSharing {
                                    error: &error.to_string(),
                                })
                                .into_owned(),
                            );
                        }
                    }
                    return Outcome::Refused(launched.message);
                }
                if !sync {
                    launched.message.push('\n');
                    launched.message.push_str(&tr(SMsg::WebuiSetupStarted));
                }
                if let Some(warning) = setup_warning {
                    launched.message.push('\n');
                    launched.message.push_str(&warning);
                }
                let ui = ctx.require::<atomcode_harness::seams::UiSvc>().ok();
                webui_feedback(launched, ui.as_deref())
            }
            // 配对屏自己关掉时交回来的那一行——不是人打的命令,所以只说一句
            // 「码给出去了」,别的什么都不做:中继还在跑,配对照旧。
            PAIRED => Outcome::Said(tr(SMsg::AppPaired).into_owned()),
            _ => Outcome::Quiet,
        }
    }
}

/// Keep the original report before the picture, including on narrow terminals
/// where the renderer omits a QR that cannot fit without cropping.
fn webui_feedback(
    launched: atomcode_daemon::WebuiLaunch,
    ui: Option<&dyn atomcode_harness::seams::UserInterface>,
) -> atomcode_tui::command::Outcome {
    if let (Some(url), Some(ui)) = (launched.qr_url.as_deref(), ui) {
        ui.say(&launched.message);
        ui.show_qr(url);
        atomcode_tui::command::Outcome::Quiet
    } else {
        atomcode_tui::command::Outcome::Said(launched.message)
    }
}

/// `/webui` 绑哪个地址。默认只听本机;`lan`(或直接写地址)才暴露出去——把一台
/// 能改你代码的机器暴露到网上是一个决定,不是默认值。
#[derive(Debug, PartialEq, Eq)]
struct WebuiOptions {
    host: String,
    port: WebuiPort,
    open_browser: bool,
    remote: bool,
}

fn webui_options(
    args: &str,
    config: &atomcode_config::config::WebuiConfig,
) -> Result<WebuiOptions, String> {
    // Explicit open may target a running instance started with a CLI override.
    let reopen = args.trim() == "open";
    let args = if reopen { "" } else { args };
    let mut host = None;
    let mut port = None;
    let mut open_browser = true;
    let mut remote = false;
    let mut local = false;
    let mut tokens = args.split_whitespace();
    let invalid = |argument: &str| tr(SMsg::WebuiInvalidArguments { argument }).into_owned();
    while let Some(token) = tokens.next() {
        match token {
            "lan" | "0.0.0.0" if host.is_none() => host = Some("0.0.0.0".to_string()),
            "--no-open" => open_browser = false,
            "--local" => local = true,
            "remote" | "--remote" if !remote => remote = true,
            _ if token == "--host" || token.starts_with("--host=") => {
                let value = token
                    .strip_prefix("--host=")
                    .or_else(|| tokens.next())
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .ok_or_else(|| invalid(token))?;
                if host.replace(value.to_string()).is_some() {
                    return Err(invalid(token));
                }
            }
            _ if token == "--port" || token.starts_with("--port=") => {
                let value = token
                    .strip_prefix("--port=")
                    .or_else(|| tokens.next())
                    .ok_or_else(|| invalid(token))?;
                let value = value.parse::<u16>().map_err(|_| invalid(token))?;
                if port.replace(value).is_some() {
                    return Err(invalid(token));
                }
            }
            _ => return Err(invalid(token)),
        }
    }
    if remote && (local || host.is_some()) {
        return Err(invalid(args));
    }
    open_browser &= !remote && host.is_none();
    let host = if remote {
        Some("127.0.0.1".into())
    } else {
        host
    };
    let (host, mut port) = crate::webui_relay::bind_options(config, host, port);
    if reopen {
        if let WebuiPort::Fixed(saved) = port {
            port = WebuiPort::ReuseOrFixed(saved);
        }
        open_browser = true;
    } else {
        open_browser &= crate::webui_relay::is_loopback(&host);
    }
    Ok(WebuiOptions {
        remote,
        host,
        port,
        open_browser,
    })
}

#[cfg(target_env = "ohos")]
async fn open_desktop() -> String {
    crate::desktop::ohos::launch().await.message()
}

/// 打开桌面端,或说它没装、去哪儿下载。
#[cfg(not(target_env = "ohos"))]
async fn open_desktop() -> String {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let env = |key: &str| std::env::var(key).ok();
    let candidates = crate::desktop::candidate_apps(&home, &env);
    match crate::desktop::detect(&candidates, |path| path.exists()) {
        Some(found) => {
            let path = found.path.display().to_string();
            match crate::desktop::launch(found) {
                Ok(()) => tr(SMsg::DesktopOpening {
                    name: found.display_name,
                    path: &path,
                })
                .into_owned(),
                Err(error) => tr(SMsg::DesktopLaunchFailed {
                    path: &path,
                    error: &error.to_string(),
                })
                .into_owned(),
            }
        }
        None => tr(SMsg::DesktopNotInstalled {
            url: crate::desktop::download_url(),
        })
        .into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_tui::command::CommandSet;
    use atomcode_tui::overlay::{Overlay, Step};
    use atomcode_tui::surface::{Key, KeyPress};

    fn webui_options(args: &str) -> Result<WebuiOptions, String> {
        super::webui_options(args, &Default::default())
    }

    /// The same file read again is the same configuration. This program is
    /// built with `serde_json/preserve_order`, under which the order of a hash map
    /// reached the hash, and a message could reload the model for no reason.
    #[test]
    fn reading_the_same_configuration_again_keeps_its_fingerprint() {
        let read = || {
            let config: atomcode_config::config::Config = toml::from_str(
                r#"
                default_provider = "a"
                [providers.a]
                type = "openai"
                model = "a"
                [providers.b]
                type = "openai"
                model = "b"
                [providers.c]
                type = "openai"
                model = "c"
                "#,
            )
            .unwrap();
            atomcode_daemon::native_live::provider_fingerprint(&config, "a").unwrap()
        };
        let first = read();
        assert!((0..32).all(|_| read() == first));
    }

    #[test]
    fn webui_reads_saved_binding_and_respects_explicit_options() {
        use atomcode_daemon::WebuiPort;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[webui]\nhost = '0.0.0.0'\nport = 20000\n").unwrap();
        let config = crate::webui_relay::load_config(&path, true).unwrap();
        let options = super::webui_options("", &config.webui).unwrap();
        assert_eq!(options.host, "0.0.0.0");
        assert_eq!(options.port, WebuiPort::Fixed(20000));
        assert_eq!(
            super::webui_options("open", &config.webui).unwrap().port,
            WebuiPort::ReuseOrFixed(20000)
        );
        assert!(!options.open_browser);
        let options = super::webui_options("--host 127.0.0.1 --port 0", &config.webui).unwrap();
        assert_eq!(options.host, "127.0.0.1");
        assert_eq!(options.port, WebuiPort::Preferred(0));
        let options = super::webui_options("remote", &config.webui).unwrap();
        assert_eq!(options.host, "127.0.0.1");
        assert_eq!(options.port, WebuiPort::Fixed(20000));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn phone_relay_rejects_early_exit_and_cleans_up_cancelled_pairing() {
        let mut child = tokio::process::Command::new("false").spawn().unwrap();
        child.wait().await.unwrap();
        let config = std::path::Path::new("unused.toml");
        let generation = {
            let mut phone = PHONE.lock().unwrap();
            phone.child = Some(child);
            phone.generation
        };
        let error = finish_phone_pairing(generation, None, config)
            .await
            .unwrap_err();
        assert_eq!(error, pt(PMsg::RelayClientExited { log: "" }));
        assert!(PHONE.lock().unwrap().child.is_none());

        let generation = {
            let mut phone = PHONE.lock().unwrap();
            phone.child = Some(
                tokio::process::Command::new("sleep")
                    .arg("30")
                    .kill_on_drop(true)
                    .spawn()
                    .unwrap(),
            );
            phone.generation
        };
        // Poll up to the first suspension, then drop the pairing future.
        tokio::select! {
            biased;
            _ = finish_phone_pairing(generation, None, config) => panic!("missing startup grace period"),
            _ = std::future::ready(()) => {}
        }
        assert!(PHONE.lock().unwrap().child.is_none());
    }

    #[test]
    fn stop_invalidates_a_phone_pairing_before_it_spawns() {
        let mut phone = PhoneRelay {
            generation: 0,
            child: None,
        };
        let generation = phone.generation;
        phone.stop();
        assert!(phone.check(generation).is_err());
    }

    #[tokio::test]
    async fn webui_can_start_standalone_without_a_model_selection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(attach_if_configured(&path), Ok(false));
        std::fs::write(&path, "").unwrap();
        assert_eq!(attach_if_configured(&path), Ok(false));
        assert!(attach(&path).await.is_err());
        std::fs::write(&path, "[invalid").unwrap();
        assert!(attach_if_configured(&path).is_err());
    }

    #[derive(Default)]
    struct QrRecording(std::sync::Mutex<Vec<(String, String)>>);

    #[async_trait::async_trait]
    impl atomcode_harness::seams::UserInterface for QrRecording {
        fn describe(&self) -> String {
            "recording".into()
        }
        async fn run(&self, _: &atomcode_plexus::Context, _: Option<String>) -> Result<(), String> {
            Ok(())
        }
        fn say(&self, text: &str) {
            self.0.lock().unwrap().push(("text".into(), text.into()));
        }
        fn show_qr(&self, url: &str) {
            self.0.lock().unwrap().push(("qr".into(), url.into()));
        }
    }

    #[test]
    fn webui_qr_keeps_the_full_text_address_before_the_picture() {
        let url = "http://192.168.1.9:20001/?token=test-token&sync=1";
        let message = format!("webui: {url}\nnetwork notice");
        let ui = QrRecording::default();
        let outcome = webui_feedback(
            atomcode_daemon::WebuiLaunch {
                message: message.clone(),
                qr_url: Some(url.into()),
                relay_target: None,
            },
            Some(&ui),
        );
        assert!(matches!(outcome, atomcode_tui::command::Outcome::Quiet));
        assert_eq!(
            *ui.0.lock().unwrap(),
            vec![("text".into(), message), ("qr".into(), url.into())]
        );
    }

    #[test]
    fn webui_without_a_qr_or_ui_keeps_the_original_report() {
        for (qr_url, has_ui) in [
            (None, true),
            (Some("http://192.168.1.9/?token=test".into()), false),
        ] {
            let ui = QrRecording::default();
            let outcome = webui_feedback(
                atomcode_daemon::WebuiLaunch {
                    message: "original report".into(),
                    qr_url,
                    relay_target: None,
                },
                if has_ui { Some(&ui) } else { None },
            );
            assert!(
                matches!(outcome, atomcode_tui::command::Outcome::Said(text) if text == "original report")
            );
            assert!(ui.0.lock().unwrap().is_empty());
        }
    }

    /// 中继给的是一个地址,拨号要 ws、手机要 https ——从同一个地址推出来,而不是
    /// 让人配两遍。
    #[test]
    fn one_relay_address_gives_both_the_dial_and_the_phones_url() {
        for (given, ws, https) in [
            (
                "wss://relay.example/ws/daemon",
                "wss://relay.example/ws/daemon",
                "https://relay.example",
            ),
            (
                "https://relay.example",
                "wss://relay.example/ws/daemon",
                "https://relay.example",
            ),
            (
                "ws://127.0.0.1:8080/ws/daemon",
                "ws://127.0.0.1:8080/ws/daemon",
                "http://127.0.0.1:8080",
            ),
            (
                "relay.example/",
                "wss://relay.example/ws/daemon",
                "relay.example",
            ),
        ] {
            assert_eq!(
                relay_urls(given),
                (ws.to_string(), https.to_string()),
                "{given}"
            );
        }
    }

    /// **码里是原串,手输的是它的 base64**:App 的扫一扫读链接本身,手输框收的是
    /// 经典界面称作「口令」的那串 base64。印反了,扫得出来的人没事,扫不出来的人
    /// 配不上对——这正是只有手输的人才会撞上的那种错。
    #[test]
    fn the_password_is_the_link_encoded_not_the_link() {
        let uri = pair_uri("https://relay.example", "tok-1", None);
        let password = password_for(&uri);
        assert_ne!(password, uri, "口令不是链接本身");
        use base64::Engine;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(password.as_bytes())
            .expect("口令是 base64");
        assert_eq!(
            String::from_utf8(decoded).expect("解出来是文本"),
            uri,
            "解开之后正是那条配对链接"
        );
    }

    /// 手机扫到的那串里,地址和机器名都得是编码过的——里面有 `:` `/` 和中文时,
    /// 不编码就是另一个链接。
    #[test]
    fn what_the_phone_scans_survives_slashes_and_spaces() {
        let uri = pair_uri("https://relay.example:8443", "tok-1", Some("我的 Mac"));
        assert!(uri.starts_with("atomcode-link://pair?r="), "{uri}");
        assert!(uri.contains("https%3A%2F%2Frelay.example%3A8443"), "{uri}");
        assert!(uri.contains("&t=tok-1"), "{uri}");
        assert!(
            uri.contains("&m=%E6%88%91%E7%9A%84%20Mac"),
            "机器名编码过:{uri}"
        );
        assert!(
            !pair_uri("https://r", "t", None).contains("&m="),
            "没有机器名就不写这一段"
        );
    }

    /// 默认只听本机。把一台能改你代码的机器暴露到网上是一个决定,不是默认值。
    #[test]
    fn sharing_stays_on_this_machine_unless_asked_otherwise() {
        assert_eq!(webui_options("").unwrap().host, "127.0.0.1");
        assert_eq!(webui_options("lan").unwrap().host, "0.0.0.0");
        assert_eq!(webui_options("0.0.0.0").unwrap().host, "0.0.0.0");
        assert_eq!(
            webui_options("--host 192.168.1.9").unwrap().host,
            "192.168.1.9"
        );
        assert_eq!(
            webui_options("--host=192.168.1.9").unwrap().host,
            "192.168.1.9"
        );
    }

    #[test]
    fn webui_sharing_is_explicit_and_does_not_open_a_local_browser() {
        assert!(webui_options("").unwrap().open_browser);
        assert!(!webui_options("").unwrap().remote);
        assert!(!webui_options("--no-open").unwrap().remote);
        for args in ["remote", "--remote", "remote --no-open"] {
            let options = webui_options(args).unwrap();
            assert!(options.remote);
            assert!(!options.open_browser);
        }
        assert!(!webui_options("lan").unwrap().open_browser);
        assert_eq!(webui_options("open").unwrap(), webui_options("").unwrap());
        assert_eq!(
            webui_options("  open  ").unwrap(),
            webui_options("").unwrap()
        );
        assert!(webui_options("open").unwrap().open_browser);
        for invalid in ["open lan", "open --no-open", "open extra"] {
            assert!(webui_options(invalid).is_err(), "{invalid}");
        }
        let mut lan_config = atomcode_config::config::WebuiConfig::default();
        for saved_host in ["0.0.0.0", "192.168.1.9"] {
            lan_config.host = Some(saved_host.into());
            assert!(
                !super::webui_options("", &lan_config).unwrap().open_browser,
                "plain /webui keeps non-loopback auto-open off for {saved_host}"
            );
            assert!(
                super::webui_options("open", &lan_config)
                    .unwrap()
                    .open_browser,
                "explicit /webui open must open browser even for saved host {saved_host}"
            );
        }
        for args in [
            "remote lan",
            "remote --local",
            "remote --host localhost",
            "remote remote",
        ] {
            assert!(webui_options(args).is_err(), "{args}");
        }
        for args in ["--local", "lan", "--host 127.0.0.1", "--host 192.168.1.9"] {
            assert!(!webui_options(args).unwrap().remote, "{args}");
        }
    }

    #[test]
    fn webui_passes_explicit_ports_and_browser_options() {
        use atomcode_daemon::WebuiPort;
        assert_eq!(webui_options("").unwrap().port, WebuiPort::Default);
        for args in [
            "--port 20001 --host 127.0.0.1 --no-open",
            "--no-open --host=127.0.0.1 --port=20001",
        ] {
            assert_eq!(
                webui_options(args).unwrap(),
                WebuiOptions {
                    host: "127.0.0.1".to_string(),
                    port: WebuiPort::Preferred(20001),
                    open_browser: false,
                    remote: false,
                }
            );
        }
        assert_eq!(webui_options("lan --port 20001").unwrap().host, "0.0.0.0");
        assert_eq!(
            webui_options("--port=0").unwrap().port,
            WebuiPort::Preferred(0)
        );
        assert_eq!(
            webui_options("--port 13457").unwrap().port,
            WebuiPort::Preferred(13457)
        );
        assert_eq!(
            webui_options("--port 65535").unwrap().port,
            WebuiPort::Preferred(65535)
        );
    }

    #[test]
    fn webui_rejects_unknown_missing_invalid_and_duplicate_arguments() {
        for args in [
            "--host",
            "--host=",
            "--host --port 20001",
            "--port",
            "--port=",
            "--port nope",
            "--port -1",
            "--port 65536",
            "--ports 20001",
            "20001",
            "stop --port 20001",
            "--port 1 --port 2",
            "lan --host 127.0.0.1",
        ] {
            assert!(webui_options(args).is_err(), "{args}");
        }
    }

    /// **配对屏关掉时交回来的那行,派发那边必须认得**。向导的落点是命令名,不是
    /// 「关掉了」这件事本身:名字两头没对上(或只改了一头),人按回车看到的就是
    /// 「没有 /app-paired 这条命令」——码扫得成、配对也照旧,屏幕上却先冒一条报错。
    #[test]
    fn the_pairing_screen_closes_with_a_command_this_row_answers() {
        let overlay = pairing_overlay(pair_uri("https://relay.example", "tok-1", None));
        assert_eq!(
            overlay.key(KeyPress::plain(Key::Enter)),
            Step::Chose(PAIRED.into()),
            "向导的落点就是它交出来的那行命令"
        );

        let commands = ShareCommands {
            festive: None,
            config_path: std::path::PathBuf::new(),
        };
        let known: Vec<String> = commands
            .commands()
            .into_iter()
            .chain(commands.hidden())
            .map(|c| c.name.to_string())
            .collect();
        assert!(
            known.contains(&PAIRED.to_string()),
            "这一行得认得 `/{PAIRED}`,否则派发报「没有这条命令」:{known:?}"
        );
    }
}

/// 手输配对用的那串「口令」:配对链接的 base64。与经典界面同一个形状——App 认的
/// 是这个,不是链接本身。
pub(crate) fn password_for(uri: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(uri.as_bytes())
}

/// 扫码配对那一屏:一张码、底下是同一串文字(码扫不出来时还能手打)。
///
/// 用向导而不是回一行字:二维码是一张位图,得按格子画,而且码要用扫码器认得的
/// 颜色——不是主题色(`docs/adr/0027`)。向导已经为登录那一步把这件事做对了。
fn pairing_overlay(uri: String) -> Arc<atomcode_tui::wizard::Wizard> {
    use atomcode_tui::wizard::{StepDef, StepKind, Wizard};
    // **码里是原串,手输的是它的 base64**。两者不是一回事:App 的「扫一扫」读
    // `atomcode-link://pair?…` 本身,而它的手输框收的是经典界面称作「口令」的
    // 那串 base64。印错一个,扫得出来的人没事,扫不出来的人配不上对。
    let password = password_for(&uri);
    let mut step = StepDef::new("pair", tr(SMsg::AppPairTitle), StepKind::Note).saying(vec![
        tr(SMsg::AppPairScan).into_owned(),
        String::new(),
        tr(SMsg::AppPairType).into_owned(),
        password,
    ]);
    if let Some(code) = atomcode_tui::qr::code(&uri) {
        step = step.showing(code);
    }
    Wizard::new(
        "app-pair",
        tr(SMsg::AppPairTitle),
        vec![step],
        Box::new(|_| {}),
        PAIRED,
    )
}
