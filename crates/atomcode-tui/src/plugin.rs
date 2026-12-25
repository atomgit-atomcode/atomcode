//! The rows: how this UI mounts into a config tree of its own.
//!
//! The screen is an App apart from the agent it drives (`docs/adr/0022` §3).
//! It holds the surface, the panels, the commands and the layout; the agent's
//! App belongs to whoever hosts it, and reaches the screen as a
//! [`HostConnection`] — the handle protocol and host control. When the host
//! replaces the session, the screen keeps its connection and starts drawing
//! the new session (`docs/adr/0022` §6).

use crate::i18n::product::{t as pt, Msg as PMsg};
use crate::i18n::{t, t_verbatim, Msg};
use std::collections::{BTreeMap, HashSet};

/// When a press landed, where, and how many in a row — the three facts a
/// double- or triple-click is made of.
///
/// A name rather than a tuple in the field: three anonymous parts, two of them
/// numbers, is a type whose meaning lives in a comment somewhere else.
type ClickStreak = (std::time::Instant, (u16, u16), u8);
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
// The one walked file tree this product has. Shared with the daemon's
// `/fs/search`, which is what the webui `@` picker asks — see `Tui::files`.
use atomcode_capabilities::file_index::FileIndex;
use atomcode_harness::seams::{UiSvc, UserInterface};
use atomcode_host_api::{HostCommand, HostConnection, HostControl, HostEvent, HostReply};
use atomcode_kernel::agent::{AgentDescription, AgentStatus};
use atomcode_kernel::event::{AgentCommand, AgentEvent, CommandId, RequestId};
use atomcode_kernel::session::{Committed, LoggedEvent, SeqNo};
use atomcode_plexus::{plexus_service, Context, Plugin};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::host::{default_layout, Host};
use crate::keymap::{Action, Keys};
use crate::module::Modules;
use crate::moment::Timestamp;
use crate::surface::{Headless, Input, Surface, Terminal};

plexus_service!(SurfaceSvc => dyn Surface, "surface", Seam, "Where a frame is painted");
plexus_service!(ProductDirsSvc => atomcode_capabilities::ProductDirs, "tui-product-dirs", Seam, "Where the product keeps its data: the image cache and the askpass socket live under it");
plexus_service!(ModulesSvc => Modules, "tui-modules", Core, "Mounted stream producers and view modules");
// The region tree, as a service, because every panel that puts itself on screen
// when it mounts needs it. Before it was a field on `Host` reachable only from
// inside this file, which is precisely why the mascot had to be a special case.
plexus_service!(LayoutSvc => crate::layout::Layout, "tui-layout", Core, "The region tree on screen");
plexus_service!(CommandsSvc => crate::command::Commands, "tui-commands", Core, "Slash commands contributed by rows");
plexus_service!(KeysSvc => crate::keymap::Keys, "tui-keys", Core, "Key bindings contributed by rows");
plexus_service!(BrandSvc => crate::content::Brand, "tui-brand", Seam, "What this build calls itself: its name, its licence, its mascot");
// The welcome block's words, as a seam: a product that already has a
// localisation provides one and the block follows `/language` with the rest of
// the product. Left unfilled, the row uses the sentences this build ships
// (`modules::welcome::ShippedWords`), so a screen with no launcher still opens.
plexus_service!(WelcomeWordsSvc => dyn crate::content::WelcomeWords, "tui-welcome-words", Seam, "The welcome block's heading and tip descriptions, in the language in force");
// What the launcher knows about this launch and the screen cannot: see
// `content::OpeningNotices`. Unfilled means a launch with nothing to report,
// which is the ordinary case.
plexus_service!(OpeningNoticesSvc => crate::content::OpeningNotices, "tui-opening-notices", Seam, "What the launcher has to say about this launch, the moment the screen opens");
plexus_service!(ModelSetupSvc => crate::model_setup::ModelSetup, "tui-model-setup", Seam, "First-run model choice and interactive sign-in cancellation");
plexus_service!(WelcomeNoteSeenSvc => dyn crate::content::WelcomeNoteSeen, "tui-welcome-note-seen", Seam, "Told once the welcome's note has actually been drawn");
// 跑一条本机命令。手势(`!`)归屏幕,开一个进程归启动器 —— 这块屏幕
// 碰不到操作系统。没填就没有这个功能,`!git status` 还是一句发给模型的话。
plexus_service!(ShellSvc => dyn crate::shell::Shell, "tui-shell", Seam, "Running a command on this machine, for the `!` gesture");
// 有没有更新的版本。联网、以及这个二进制是怎么装的,都归启动器;屏幕只画它说的话。
plexus_service!(UpdateCheckSvc => dyn crate::update::UpdateCheck, "tui-update-check", Seam, "Whether a newer build is out, in the words the status row shows");
// 共享出去之后,手机或浏览器请这块屏幕跑一条命令。跑什么、准不准跑归屏幕
// (`crate::remote`),线路归启动器——这块屏幕不认识 daemon。没填就没有这条路。
plexus_service!(RemoteSvc => dyn crate::remote::Remote, "tui-remote", Seam, "Commands the phone or the browser asks this screen to run, and where their answers go");
plexus_service!(AgentClientSvc => AgentClient, "tui-agent-client", Core, "The screen's end of its connection to the agent");
// Declared here, by the one that consumes it (`docs/adr/0021` §6): whoever
// launches the screen fills it with what its host handed over.
plexus_service!(ConnectionSvc => Connection, "agent-connection", Seam, "What the host handed this screen: its agent and host control");
// Provided by the loop once it exists, so whatever is working outside it can
// say that what is on screen changed.
plexus_service!(RepaintSvc => dyn Repaint, "tui-repaint", Seam, "Ask for a frame from outside the loop");
// And what a trip that is already running has got to. A sign-in takes minutes
// and every second of it looks the same from the panel — the row says the
// action's name and cannot know more — so the one running it says which step it
// is on. Declared by this row and filled by it, like `RepaintSvc`.
plexus_service!(McpPhaseSvc => dyn McpPhase, "tui-mcp-phase", Seam, "Say which step a running MCP action has reached");

/// The connection a launcher hands the screen, taken once when it runs.
pub struct Connection(Mutex<Option<HostConnection>>);

impl Connection {
    pub fn new(connection: HostConnection) -> Self {
        Self(Mutex::new(Some(connection)))
    }
    fn take(&self) -> Option<HostConnection> {
        self.0.lock().expect("connection poisoned").take()
    }
    /// Stand something between the screen and its host control, before the
    /// screen runs and takes the connection.
    ///
    /// Exists for test rigs: a rig that wants the screen to see a host that
    /// answers some commands differently (e.g. one from before a command
    /// existed). Not a launcher seam. A no-op once the screen has taken it.
    #[doc(hidden)]
    pub fn wrap_control(&self, wrap: impl FnOnce(Arc<dyn HostControl>) -> Arc<dyn HostControl>) {
        if let Some(connection) = self.0.lock().expect("connection poisoned").as_mut() {
            connection.control = wrap(connection.control.clone());
        }
    }
}
// Mounted cell-grid bitmaps. The host holds the table and puts a snapshot into
// every frame's `Moment`; a row reaches it here to mount and repaint. See
// `docs/adr/0027`.
plexus_service!(RastersSvc => crate::raster::Rasters, "tui-rasters", Core, "Cell-grid bitmaps, addressed by (module id, key)");

// The settings, as the launcher reads them. A seam rather than a core service,
// and declared by the one that consumes it (`docs/adr/0021` §6), like
// `ConnectionSvc`: which file the configuration lives in, and what writing it
// back means, belong to the product. A screen that read the file itself would be
// reading the product's own state, which is what makes it a separate App
// (`docs/adr/0022` §3).
plexus_service!(SettingsSvc => dyn crate::settings::Settings, "tui-settings", Seam, "The settings a launcher can read and change");

// The providers, on the same terms and for the same reason: which accounts
// exist, what a protocol is called, and what writing one back to the
// configuration means are the product's answers. This one carries a credential
// on its way *in* and never on its way out — see `crate::providers`.
plexus_service!(ProvidersSvc => dyn crate::providers::Providers, "tui-providers", Seam, "The provider accounts and models a launcher can read and change");
// And the plugins, on the same terms: which marketplaces are registered and
// what they carry is the product's answer, and every change to it is a `git`
// this crate must not know how to run — see `crate::plugins`.
plexus_service!(PluginsSvc => dyn crate::plugins::Plugins, "tui-plugins", Seam, "The plugins and marketplaces a launcher can read and change");
// And the tool catalog, on the same terms: what the model can call right now is
// a fact of the running tree, which this crate may not reach into
// (`docs/adr/0022` §3) — so it arrives over a seam like everything else.
plexus_service!(ToolCatalogSvc => dyn crate::tools::Tools, "tui-tools", Seam, "The tool catalog a person can look at and switch, one tool at a time");
// And the MCP servers, on the same terms and for the same reason: which servers
// exist, whether this project is trusted, and what changing one means are the
// running tree's answers, and this crate may not reach into it (`docs/adr/0022`
// §3). The name here is the one the launcher's row declares in its `provides()`.
plexus_service!(McpSvc => dyn crate::mcp::Mcp, "tui-mcp", Seam, "The MCP servers a person can look at, drill into and change");
plexus_service!(RewindSvc => dyn crate::rewind::Rewind, "tui-rewind", Seam, "The turns this session can be taken back to, and the taking back");
// Throwing a stored session away: the store is on disk and this crate does not
// reach disks (`docs/adr/0022` §3), so the panel asks over a seam.
plexus_service!(ResumeSvc => dyn crate::resume::Resume, "tui-resume-store", Seam, "Throwing away a stored session the resume panel lists");
// The directories a person marked to come back to: kept in the launcher's
// configuration file, which this crate does not read.
plexus_service!(PlacesSvc => dyn crate::places::Places, "tui-places", Seam, "The directories a person marked for `/cd` to offer first");
// And the seed installation, on the same terms: unpacking the embedded seeds,
// scanning the project and locking a file are the launcher's to do — this crate
// keeps its `atomcode-capabilities` features down to `tools` on purpose, and
// `/setup` on a brand-new machine is the one thing that needs more than that.
plexus_service!(SetupSvc => dyn crate::setup::Setup, "tui-setup", Seam, "Inspecting project capabilities, reviewing setup actions, and bootstrapping seed skills");
plexus_service!(MigrationSvc => dyn crate::migration::Migration, "tui-migration", Seam, "Read the assets another AI coding agent left behind");

/// The session's clock, and the only place this crate reads one.
///
/// Current time is injected into `Moment`, so render can compare it with a
/// committed start or a runtime progress sample without reading a clock
/// (`docs/adr/0008`). Read here because the host loop is the
/// only thing that knows when *now* is: it wakes for a fact, for a key and for a
/// tick, and each of those is a moment the screen is painted from.
struct Clock {
    started: std::time::Instant,
    /// Unix milliseconds by the machine's own clock.
    wall: fn() -> Option<u64>,
}

impl Clock {
    /// Start counting. Called before anything can commit a fact, so a turn that
    /// opens during start-up is measured on the same clock as every later one.
    fn start() -> Self {
        Self {
            started: std::time::Instant::now(),
            wall: || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
            },
        }
    }

    /// How long this session has been on screen.
    fn reading(&self) -> Timestamp {
        // Milliseconds since the loop started, saturated rather than wrapped: a
        // u64 of milliseconds is 584 million years, and a number that suddenly
        // went backwards would read as a turn that started in the future.
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Timestamp::millis(ms)
    }

    fn stamp(&self, moment: &mut crate::moment::Moment) {
        moment.now = self.reading();
        // Read each time, never a start plus `now`: the monotonic clock may stand
        // still while the machine sleeps, and a screen left open overnight would
        // go on showing yesterday.
        moment.unix_ms = (self.wall)();
    }
}

/// The screen's end of its connection to the agent.
///
/// Everything this UI tells the agent goes through here as an
/// [`AgentCommand`], and everything the screen knows about the session it
/// draws — its facts, its description, whether it is busy — it learned from
/// what came back. It reads no service of the agent's own: the agent is in
/// another App, and possibly another process.
#[derive(Default)]
pub struct AgentClient {
    link: Mutex<Option<Link>>,
    view: Mutex<Views>,
    receipts: AtomicU64,
    history_sink: Mutex<Option<mpsc::UnboundedSender<Wake>>>,
    history_enabled: AtomicBool,
    /// The one add that may also take the session to its model, while the
    /// person has no model to talk to: the request that claimed it, by number.
    ///
    /// Here rather than on the providers panel, which can be closed and opened
    /// again while that add is still on its way: the claim has to outlive the
    /// panel, and a later explicit switch has to be able to take it back.
    auto_use: Mutex<AutoUse>,
    auto_use_requests: AtomicU64,
}

/// Where the one add-and-use stands ([`AgentClient::claim_auto_use`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AutoUse {
    /// An add may claim it.
    #[default]
    Free,
    /// This request claimed it when it was sent; its write is on its way.
    Held(u64),
    /// This request's write landed and its switch is running.
    Switching(u64),
    /// A switch went through (this one, or one the person made): no other
    /// add claims one until the person is without a model again.
    Spent,
}

struct Link {
    commands: mpsc::UnboundedSender<AgentCommand>,
    control: Arc<dyn HostControl>,
}

/// What this screen follows: one session, and the members of its team the
/// person has looked at (`docs/adr/0023` §3).
#[derive(Default)]
struct Views {
    /// Receipt after a switched session's initial history, on the same event
    /// stream as its facts. Until it arrives, intermediate backfill is not painted.
    replay_receipt: Option<CommandId>,
    /// The session the host gave: the lead, when there is a team.
    root: String,
    /// The one on screen — the root, or a member of its team.
    on_screen: String,
    /// Each followed session's facts and description, kept while another is on
    /// screen: switching back draws what is here rather than asking again.
    sessions: std::collections::HashMap<String, SessionView>,
    /// The root's team, by session id, as members joined and left.
    members: std::collections::BTreeSet<String>,
    /// A `/model` moved the lead's selection id since the providers list was
    /// last marked ([`AgentClient::take_remark`]).
    remark: bool,
    /// Invocations whose successful acknowledgement is drawn from session facts.
    /// Retain the compact line until the reply, so failures can still echo it.
    turn_invocations: std::collections::HashMap<CommandId, String>,
    memory_invocations: std::collections::HashMap<CommandId, String>,
    policy_invocations: std::collections::HashMap<CommandId, PolicyInvocation>,
}

// A session switch discards Views. A late receipt must still be identifiable
// so it cannot fall through to ordinary command output on the new screen.
const POLICY_RECEIPT: &str = "tui-policy-";

struct PolicyInvocation {
    session: String,
    intervention: u64,
    instructions: bool,
}

/// One followed session, as its facts and events have described it.
#[derive(Default)]
struct SessionView {
    /// Presentation only. The runtime still checks every choice.
    policy_panel: Option<(atomcode_kernel::event::PolicyIntervention, u64)>,
    policy_instructions_shown: bool,
    /// The last fact folded.
    high: Option<SeqNo>,
    events: Vec<LoggedEvent>,
    history: Option<atomcode_kernel::session::history::Cursor>,
    history_request: Option<u64>,
    history_seed: Vec<Committed>,
    described: Option<AgentDescription>,
    /// Runtime-owned selection id reported by host control, cached for drawing.
    /// The wire model name alone cannot distinguish accounts serving the same
    /// model. This is a presentation projection, never a configuration default.
    selection: Option<String>,
    /// Latest host query; an older reply must not replace a newer selection.
    selection_request: Option<u64>,
    status: Option<AgentStatus>,
    /// Messages sent and not yet taken by a turn.
    outstanding: HashSet<CommandId>,
}

impl SessionView {
    fn settled(&self) -> bool {
        self.outstanding.is_empty() && matches!(self.status, None | Some(AgentStatus::Idle))
    }
}

impl Views {
    fn screen(&self) -> Option<&SessionView> {
        self.sessions.get(&self.on_screen)
    }

    /// `command`, for the agent on screen: as it is for the root, addressed to
    /// the member otherwise.
    fn addressed(&self, command: AgentCommand) -> AgentCommand {
        if self.on_screen == self.root {
            command
        } else {
            AgentCommand::To {
                session: self.on_screen.clone(),
                command: Box::new(command),
            }
        }
    }
}

impl AgentClient {
    pub(crate) fn connect(
        &self,
        commands: mpsc::UnboundedSender<AgentCommand>,
        control: Arc<dyn HostControl>,
    ) {
        *self.link.lock().expect("client poisoned") = Some(Link { commands, control });
    }

    fn command(&self, command: AgentCommand) {
        if let Some(link) = self.link.lock().expect("client poisoned").as_ref() {
            let _ = link.commands.send(command);
        }
    }

    /// The session on screen.
    pub fn session(&self) -> String {
        self.view.lock().expect("client poisoned").on_screen.clone()
    }

    /// The session this screen follows — the lead, when there is a team.
    pub fn root(&self) -> String {
        self.view.lock().expect("client poisoned").root.clone()
    }

    /// The last fact of the session this screen follows — what a host command
    /// about its conversation is based on (`docs/adr/0021` §9).
    pub fn root_high(&self) -> atomcode_kernel::session::SeqNo {
        let views = self.view.lock().expect("client poisoned");
        views
            .sessions
            .get(&views.root)
            .and_then(|view| view.high)
            .unwrap_or(0)
    }

    /// The facts of the session on screen, borrowed — no copy.
    ///
    /// [`Self::events`] clones the whole conversation: every message, every
    /// tool output, every byte of it. On a long session that is megabytes per
    /// call, and the callers below ask for it while a turn is going. This lends
    /// the slice instead, so the reading happens in place and nothing is
    /// copied.
    ///
    /// The lock is held while `read` runs, so `read` must not call back into
    /// this client: the lock is not reentrant, and doing so would deadlock.
    pub fn with_events<R>(&self, read: impl FnOnce(&[LoggedEvent]) -> R) -> R {
        let views = self.view.lock().expect("client poisoned");
        match views.screen() {
            Some(view) => read(&view.events),
            None => read(&[]),
        }
    }

    /// The screen's facts and the lead's, borrowed in one look.
    ///
    /// The two are the same conversation whenever the screen shows the lead —
    /// which is the ordinary case — and the ask path used to copy them apart:
    /// the same data, copied twice over. One look gives both.
    ///
    /// The lock is held while `read` runs; see [`Self::with_events`].
    pub fn with_screen_and_root_events<R>(
        &self,
        read: impl FnOnce(&[LoggedEvent], &[LoggedEvent]) -> R,
    ) -> R {
        let views = self.view.lock().expect("client poisoned");
        let screen = views
            .screen()
            .map(|view| view.events.as_slice())
            .unwrap_or(&[]);
        let root = views
            .sessions
            .get(&views.root)
            .map(|view| view.events.as_slice())
            .unwrap_or(&[]);
        read(screen, root)
    }

    /// The facts of the session on screen so far, in log order.
    pub fn events(&self) -> Vec<LoggedEvent> {
        self.view
            .lock()
            .expect("client poisoned")
            .screen()
            .map(|v| v.events.clone())
            .unwrap_or_default()
    }

    /// What the agent on screen was last described as.
    pub fn described(&self) -> Option<AgentDescription> {
        self.view
            .lock()
            .expect("client poisoned")
            .screen()
            .and_then(|v| v.described.clone())
    }

    fn member_cwd(&self) -> Option<String> {
        let views = self.view.lock().expect("client poisoned");
        if views.on_screen == views.root {
            return None;
        }
        views.screen()?.described.as_ref()?.working_dir.clone()
    }

    /// The selection id host control accepted, so the providers list can mark
    /// the row the session is on while the two accounts running the same model
    /// are still indistinguishable by the wire name alone.
    ///
    /// Kept on the **lead**: `/model` switches the session this screen follows
    /// (`SwitchModel { session: root }`), whichever tab it was typed on. Kept
    /// on the tab instead, a member would be labelled with the lead's account
    /// and the lead would lose the id it was switched to.
    ///
    /// A moved id asks for the list to be marked again. The host's reply and
    /// the description it causes travel apart — the reply over host control,
    /// `Described` from a watcher of the runtime's events — so the description
    /// may well have been folded, and the list marked, while this id was still
    /// the old one. Switching between two accounts sending the same name, the
    /// old id still matches the wire name and that mark would stand.
    pub(crate) fn chose_model(&self, selection: Option<String>) {
        let mut views = self.view.lock().expect("client poisoned");
        let root = views.root.clone();
        if let Some(view) = views.sessions.get_mut(&root) {
            // A reply accepted after an older query supersedes that query.
            view.selection_request = None;
            if view.selection != selection {
                view.selection = selection;
                views.remark = true;
            }
        }
    }

    /// Whether an add may still claim the switch: nothing holds it, and no
    /// switch since the person last had no model has used it up.
    pub(crate) fn auto_use_free(&self) -> bool {
        *self.auto_use.lock().expect("client poisoned") == AutoUse::Free
    }

    /// Claim the switch for a new request, answering with its number.
    pub(crate) fn claim_auto_use(&self) -> u64 {
        let request = self.auto_use_requests.fetch_add(1, Ordering::Relaxed) + 1;
        *self.auto_use.lock().expect("client poisoned") = AutoUse::Held(request);
        request
    }

    /// Take the claim for `request`'s switch: true only when it still holds
    /// it. Taken is not free — while the switch runs, and after it succeeds,
    /// no other add may claim one.
    pub(crate) fn take_auto_use(&self, request: u64) -> bool {
        let mut claim = self.auto_use.lock().expect("client poisoned");
        if *claim == AutoUse::Held(request) {
            *claim = AutoUse::Switching(request);
            return true;
        }
        false
    }

    /// `request`'s switch went through: the claim is used up.
    pub(crate) fn auto_use_switched(&self, request: u64) {
        let mut claim = self.auto_use.lock().expect("client poisoned");
        if *claim == AutoUse::Switching(request) {
            *claim = AutoUse::Spent;
        }
    }

    /// `request` failed — its write or its switch: let go of the claim if it is
    /// still its own, never another request's, so the person can try again.
    pub(crate) fn release_auto_use(&self, request: u64) {
        let mut claim = self.auto_use.lock().expect("client poisoned");
        if matches!(*claim, AutoUse::Held(r) | AutoUse::Switching(r) if r == request) {
            *claim = AutoUse::Free;
        }
    }

    /// The person chose a model themselves: no add still on its way may switch
    /// the session away from it afterwards. The add still lands, and the claim
    /// is used up — they have a model now.
    pub(crate) fn revoke_auto_use(&self) {
        *self.auto_use.lock().expect("client poisoned") = AutoUse::Spent;
    }

    /// The person has a model to talk to again: a used-up claim is free for
    /// the next time they have none.
    pub(crate) fn settle_auto_use(&self) {
        let mut claim = self.auto_use.lock().expect("client poisoned");
        if *claim == AutoUse::Spent {
            *claim = AutoUse::Free;
        }
    }

    /// Ask the host for its runtime-owned selection. Wire names and the
    /// configuration file's default cannot distinguish two live accounts.
    pub(crate) fn refresh_model_selection(self: &Arc<Self>, session: &str) {
        if session != self.root() {
            return;
        }
        let Some(control) = self.control() else {
            return;
        };
        let Some(wake) = self.history_sink.lock().expect("client poisoned").clone() else {
            return;
        };
        let request = self.receipts.fetch_add(1, Ordering::Relaxed);
        {
            let mut views = self.view.lock().expect("client poisoned");
            let Some(view) = views.sessions.get_mut(session) else {
                return;
            };
            view.selection_request = Some(request);
        }
        let client = self.clone();
        let session = session.to_string();
        tokio::spawn(async move {
            let selection = match control
                .call(HostCommand::Models {
                    session: session.clone(),
                })
                .await
            {
                Ok(HostReply::Models { current, .. }) => current,
                _ => None,
            };
            if client.accept_model_selection(&session, request, selection) {
                let _ = wake.send(Wake::Fact);
            }
        });
    }

    fn accept_model_selection(
        &self,
        session: &str,
        request: u64,
        selection: Option<String>,
    ) -> bool {
        let mut views = self.view.lock().expect("client poisoned");
        let Some(view) = views.sessions.get_mut(session) else {
            return false;
        };
        if view.selection_request != Some(request) {
            return false;
        }
        view.selection_request = None;
        if view.selection == selection {
            return false;
        }
        view.selection = selection;
        views.remark = true;
        true
    }

    /// Whether a `/model` moved the selection id since this was last asked —
    /// the loop marks the providers list again when it did.
    pub(crate) fn take_remark(&self) -> bool {
        std::mem::take(&mut self.view.lock().expect("client poisoned").remark)
    }

    /// The selection id the session on screen is on, when this screen knows it
    /// (refreshed from host control as well as an accepted local choice).
    pub fn selection(&self) -> Option<String> {
        self.view
            .lock()
            .expect("client poisoned")
            .screen()
            .and_then(|v| v.selection.clone())
    }

    /// Host control, once connected.
    pub fn control(&self) -> Option<Arc<dyn HostControl>> {
        self.link
            .lock()
            .expect("client poisoned")
            .as_ref()
            .map(|link| link.control.clone())
    }

    /// Something this screen sent the agent on screen has not been taken by a
    /// turn yet.
    pub(crate) fn sent_and_waiting(&self) -> bool {
        let views = self.view.lock().expect("client poisoned");
        views
            .screen()
            .is_some_and(|view| !view.outstanding.is_empty())
    }

    /// Nothing sent to the agent on screen is still waiting for a turn, and it
    /// says it is idle.
    pub fn settled(&self) -> bool {
        let views = self.view.lock().expect("client poisoned");
        views.screen().is_none_or(SessionView::settled)
    }

    /// [`settled`](Self::settled), for the session this screen follows rather
    /// than the one on screen — they differ while a member is looked at, and
    /// quitting is about the lead's turn whichever is up.
    pub fn root_settled(&self) -> bool {
        let views = self.view.lock().expect("client poisoned");
        views
            .sessions
            .get(&views.root)
            .is_none_or(SessionView::settled)
    }

    /// What `session` last said it was doing, when it has said.
    pub(crate) fn status_of(&self, session: &str) -> Option<AgentStatus> {
        self.view
            .lock()
            .expect("client poisoned")
            .sessions
            .get(session)
            .and_then(|view| view.status)
    }

    /// A fresh receipt, for a message this screen sends some other way than
    /// [`Self::send`] (`/queue`).
    pub fn receipt(&self) -> CommandId {
        format!("tui-{}", self.receipts.fetch_add(1, Ordering::SeqCst))
    }

    /// Say something to the agent on screen.
    pub fn send(
        &self,
        text: String,
        images: Vec<atomcode_kernel::message::ImageContent>,
    ) -> CommandId {
        self.send_with(text, images, Vec::new())
    }

    /// 同上,另带上人在本地做过的事。
    ///
    /// `context` 不是人说的话,是人**做的事**(跑过的 `!` 命令与它们的
    /// 输出)。跟着消息一起过去而不是单独开一个回合:跑一条命令不是在对
    /// 模型说话,但接下来那句话往往指的就是它。
    pub fn send_with(
        &self,
        text: String,
        images: Vec<atomcode_kernel::message::ImageContent>,
        context: Vec<String>,
    ) -> CommandId {
        let id = format!("tui-{}", self.receipts.fetch_add(1, Ordering::SeqCst));
        let inner = match context.is_empty() {
            true => AgentCommand::SendMessage { text, images },
            false => AgentCommand::SendMessageWithContext {
                text,
                images,
                context: context.join("\n\n"),
            },
        };
        let command = {
            let mut views = self.view.lock().expect("client poisoned");
            let on_screen = views.on_screen.clone();
            if let Some(view) = views.sessions.get_mut(&on_screen) {
                view.outstanding.insert(id.clone());
            }
            views.addressed(AgentCommand::Tagged {
                id: id.clone(),
                command: Box::new(inner),
            })
        };
        self.command(command);
        id
    }
    /// Stop the turn of the agent on screen.
    pub fn cancel(&self) {
        let command = self
            .view
            .lock()
            .expect("client poisoned")
            .addressed(AgentCommand::Cancel);
        self.command(command);
    }
    /// Stop the turn of the session this screen follows and of every member of
    /// its team; the members stay (`docs/adr/0023` §9). Says how many members it
    /// asked.
    pub fn cancel_all(&self) -> usize {
        self.command(AgentCommand::Cancel);
        let members = self.view.lock().expect("client poisoned").members.clone();
        for session in &members {
            self.command(AgentCommand::To {
                session: session.clone(),
                command: Box::new(AgentCommand::Cancel),
            });
        }
        members.len()
    }
    /// Run a command from the catalog of the agent on screen.
    pub fn invoke(&self, name: &str, args: &str) {
        self.invoke_with_images(name, args, Vec::new());
    }

    /// Capture the destination and panel together. A queued reply to a
    /// replaced question must never be addressed to the new selection.
    fn invoke_policy(&self, word: &str, panel: Option<u64>) -> bool {
        let mut views = self.view.lock().expect("client poisoned");
        let Some((intervention, current)) = views.screen().and_then(|v| v.policy_panel.as_ref())
        else {
            return false;
        };
        if panel.is_some_and(|id| id != *current) {
            return false;
        }
        let intervention = intervention.id;
        let session = views.on_screen.clone();
        let id = format!(
            "{POLICY_RECEIPT}{}",
            self.receipts.fetch_add(1, Ordering::SeqCst)
        );
        views.policy_invocations.insert(
            id.clone(),
            PolicyInvocation {
                session: session.clone(),
                intervention,
                instructions: word == "how",
            },
        );
        drop(views);
        self.command(AgentCommand::Invoke {
            id,
            session,
            name: "policy".into(),
            args: word.into(),
            images: Vec::new(),
        });
        true
    }

    pub fn invoke_with_images(
        &self,
        name: &str,
        args: &str,
        images: Vec<atomcode_kernel::message::ImageContent>,
    ) {
        if name == "policy"
            && images.is_empty()
            && matches!(args.trim(), "how" | "done" | "skip" | "end")
            && self.invoke_policy(args.trim(), None)
        {
            return;
        }
        let id = format!("tui-{}", self.receipts.fetch_add(1, Ordering::SeqCst));
        let session = self.session();
        if crate::commands::catalog_command_starts_turn(
            &self.described().map(|d| d.commands).unwrap_or_default(),
            name,
            args,
        ) {
            self.view
                .lock()
                .expect("client poisoned")
                .turn_invocations
                .insert(
                    id.clone(),
                    format!(
                        "/{name}{}",
                        if args.trim().is_empty() {
                            String::new()
                        } else {
                            format!(" {}", args.trim())
                        }
                    ),
                );
        }
        let memory_listing = (name == "memory")
            .then(|| atomcode_capabilities::memory::input::parse("list", args).ok())
            .flatten()
            .filter(|input| input.is_listing());
        if memory_listing.is_some() {
            self.view
                .lock()
                .expect("client poisoned")
                .memory_invocations
                .insert(id.clone(), session.clone());
        }
        self.command(AgentCommand::Invoke {
            images,
            id,
            session,
            name: name.to_string(),
            args: if memory_listing.as_ref().is_some_and(|input| !input.json) {
                format!("--json {}", args.trim())
            } else {
                args.to_string()
            },
        });
    }
    /// Ask every followed session to describe itself again.
    ///
    /// For a change that moves no fact, only what a row *says* — the language.
    /// Host control re-describes the sessions it serves when it applies the
    /// language itself; the settings panel writes through the port, which the
    /// host never sees, so the screen asks for the same refresh here.
    ///
    /// A re-subscribe from the next fact, not the first: this refreshes the
    /// description, and replaying the log to learn it again would redraw the
    /// conversation to say the same thing in another language.
    pub(crate) fn refresh_descriptions(&self) {
        let from: Vec<(String, SeqNo)> = {
            let views = self.view.lock().expect("client poisoned");
            views
                .sessions
                .iter()
                .map(|(session, view)| {
                    (
                        session.clone(),
                        view.high.map_or(0, |high| high.saturating_add(1)),
                    )
                })
                .collect()
        };
        for (session, from) in from {
            self.command(AgentCommand::Subscribe { session, from });
        }
    }

    /// Compact the conversation of the agent on screen.
    pub fn compact(&self, focus: Option<String>) {
        let command = self
            .view
            .lock()
            .expect("client poisoned")
            .addressed(AgentCommand::Compact { focus });
        self.command(command);
    }
    pub fn shutdown(&self) {
        self.command(AgentCommand::Shutdown);
    }
    fn respond(&self, id: RequestId, value: Value) {
        self.command(AgentCommand::Respond { id, value });
    }

    /// Draw `session` from its first fact. Whatever was followed before — the
    /// session and any member looked at — is let go.
    pub(crate) fn follow(&self, session: &str) {
        self.follow_inner(session, false);
    }

    fn follow_switched(&self, session: &str) {
        self.follow_inner(session, true);
    }

    fn replaying(&self) -> bool {
        self.view
            .lock()
            .expect("client poisoned")
            .replay_receipt
            .is_some()
    }

    fn finish_replay(&self, command: &str) -> bool {
        let mut views = self.view.lock().expect("client poisoned");
        if views.replay_receipt.as_deref() != Some(command) {
            return false;
        }
        views.replay_receipt = None;
        true
    }

    fn follow_inner(&self, session: &str, switched: bool) {
        let receipt = switched.then(|| {
            format!(
                "tui-replay-{}",
                self.receipts.fetch_add(1, Ordering::SeqCst)
            )
        });
        let previous = {
            let mut views = self.view.lock().expect("client poisoned");
            let previous: Vec<String> = views.sessions.keys().cloned().collect();
            *views = Views {
                root: session.to_string(),
                on_screen: session.to_string(),
                replay_receipt: receipt.clone(),
                ..Views::default()
            };
            views
                .sessions
                .insert(session.to_string(), SessionView::default());
            previous
        };
        for old in previous.into_iter().filter(|old| old != session) {
            self.command(AgentCommand::Unsubscribe { session: old });
        }
        if !self.request_history(session, None, true) {
            self.subscribe_history(session, 0);
        }
    }

    fn subscribe_history(&self, session: &str, from: SeqNo) {
        let receipt = self
            .view
            .lock()
            .expect("client poisoned")
            .replay_receipt
            .clone();
        let subscribe = AgentCommand::Subscribe {
            session: session.into(),
            from,
        };
        self.command(match receipt {
            Some(id) => AgentCommand::Tagged {
                id,
                command: Box::new(subscribe),
            },
            None => subscribe,
        });
    }

    fn request_history(
        &self,
        session: &str,
        cursor: Option<atomcode_kernel::session::history::Cursor>,
        initial: bool,
    ) -> bool {
        if !self.history_enabled.load(Ordering::SeqCst) {
            return false;
        }
        let Some(sink) = self.history_sink.lock().expect("client poisoned").clone() else {
            return false;
        };
        let Some(control) = self.control() else {
            return false;
        };
        let request = self.receipts.fetch_add(1, Ordering::SeqCst);
        {
            let mut views = self.view.lock().expect("client poisoned");
            let Some(view) = views.sessions.get_mut(session) else {
                return false;
            };
            if view.history_request.is_some() {
                return false;
            }
            view.history_request = Some(request);
        }
        let session = session.to_string();
        tokio::spawn(async move {
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                control.call(HostCommand::DisplayHistory {
                    session: session.clone(),
                    cursor: cursor.clone(),
                    turns: atomcode_kernel::session::history::DEFAULT_TURNS,
                }),
            )
            .await
            .unwrap_or(Err(atomcode_host_api::HostError::Unavailable));
            let _ = sink.send(Wake::History {
                session,
                request,
                initial,
                cursor,
                result,
            });
        });
        true
    }

    fn request_older(&self) {
        let (session, cursor) = {
            let views = self.view.lock().expect("client poisoned");
            let Some(view) = views.screen() else {
                return;
            };
            if view.history_request.is_some() {
                return;
            }
            (views.on_screen.clone(), view.history.clone())
        };
        if let Some(cursor) = cursor {
            self.request_history(&session, Some(cursor), false);
        }
    }

    /// Let a member go once it has left the team — unless it is on screen,
    /// where its facts are what is being read. Its figures stay on the
    /// roster; its facts would otherwise be kept for the life of the session,
    /// one more subagent's every tool result at a time. Looking at it later
    /// (`/agents`) follows it afresh from its first fact.
    pub(crate) fn unwatch_member(&self, session: &str) {
        {
            let mut views = self.view.lock().expect("client poisoned");
            if views.on_screen == session || views.root == session {
                return;
            }
            if views.sessions.remove(session).is_none() {
                return;
            }
        }
        self.command(AgentCommand::Unsubscribe {
            session: session.to_string(),
        });
    }

    /// Follow a member of the team from its first fact without putting it on
    /// screen — so the team panel can say how far it has got (its context
    /// size), and looking at it later draws what is already here instead of
    /// waiting for a replay.
    pub(crate) fn watch_member(&self, session: &str) {
        {
            let mut views = self.view.lock().expect("client poisoned");
            if views.sessions.contains_key(session) {
                return;
            }
            views
                .sessions
                .insert(session.to_string(), SessionView::default());
        }
        self.command(AgentCommand::Subscribe {
            session: session.to_string(),
            from: 0,
        });
    }

    /// Put `session` — the root or a member of its team — on screen. `None` when
    /// it already is; otherwise what is known of it so far, to draw from. A
    /// member looked at for the first time is followed from its first fact, and
    /// stays followed: looking at it again draws what arrived meanwhile.
    pub(crate) fn look_at(&self, session: &str) -> Option<Vec<LoggedEvent>> {
        let (known, subscribe) = {
            let mut views = self.view.lock().expect("client poisoned");
            if views.on_screen == session {
                return None;
            }
            views.on_screen = session.to_string();
            match views.sessions.get(session) {
                Some(view) => (view.events.clone(), false),
                None => {
                    views
                        .sessions
                        .insert(session.to_string(), SessionView::default());
                    (Vec::new(), true)
                }
            }
        };
        if subscribe {
            self.command(AgentCommand::Subscribe {
                session: session.to_string(),
                from: 0,
            });
        }
        Some(known)
    }

    /// Keep a fact of a followed session. `true` when it is the one on screen
    /// and new, which is when it is drawn.
    pub(crate) fn keep(&self, committed: &Committed) -> bool {
        let mut views = self.view.lock().expect("client poisoned");
        let on_screen = views.on_screen == committed.session;
        let Some(view) = views.sessions.get_mut(&committed.session) else {
            return false;
        };
        if view.high.is_some_and(|h| committed.seq <= h) {
            return false;
        }
        if matches!(
            committed.event,
            atomcode_kernel::session::SessionEvent::Rewound { .. }
                | atomcode_kernel::session::SessionEvent::Interrupted { undone: true, .. }
                | atomcode_kernel::session::SessionEvent::Compacted { .. }
                | atomcode_kernel::session::SessionEvent::MessagesRewritten { .. }
                | atomcode_kernel::session::SessionEvent::ToolResultsStubbed { .. }
        ) {
            // The log is append-only. Rebase the omitted range only after this
            // view observed the mutation; a response based on the earlier
            // revision is discarded. Current undo markers are applied after
            // prepending original historical events.
            if let Some(cursor) = &mut view.history {
                cursor.revision = committed.seq;
            }
            view.history_request = None;
        }
        view.high = Some(committed.seq);
        view.events.push(LoggedEvent {
            seq: committed.seq,
            at: committed.at,
            event: committed.event.clone(),
        });
        // Same rule as the agent's own log: what is drawn from here later is
        // what a resumed session draws, without the settled rounds' chunks.
        atomcode_kernel::session::settle_transients(&mut view.events);
        on_screen
    }

    pub(crate) fn describe(&self, description: &AgentDescription) {
        let mut views = self.view.lock().expect("client poisoned");
        if let Some(view) = views.sessions.get_mut(&description.session) {
            view.described = Some(description.clone());
        }
    }

    /// A member of the root joined, or left.
    fn member(&self, session: &str, joined: bool) {
        let mut views = self.view.lock().expect("client poisoned");
        if joined {
            views.members.insert(session.to_string());
        } else {
            views.members.remove(session);
        }
    }

    /// `true` when it is the session on screen.
    pub(crate) fn status(&self, session: &str, status: AgentStatus) -> bool {
        let mut views = self.view.lock().expect("client poisoned");
        if let Some(view) = views.sessions.get_mut(session) {
            view.status = Some(status);
        }
        views.on_screen == session
    }

    /// The level host control accepted, onto the description the screen holds
    /// until the agent is described again.
    pub(crate) fn chose_effort(&self, level: Option<atomcode_kernel::provider::ReasoningEffort>) {
        let mut views = self.view.lock().expect("client poisoned");
        let on_screen = views.on_screen.clone();
        if let Some(described) = views
            .sessions
            .get_mut(&on_screen)
            .and_then(|v| v.described.as_mut())
        {
            described.reasoning_effort = level;
        }
    }

    fn answered(&self, receipt: &str) {
        for view in self
            .view
            .lock()
            .expect("client poisoned")
            .sessions
            .values_mut()
        {
            view.outstanding.remove(receipt);
        }
    }
}

/// Put `picked`, a row of the `@` menu, in place of the `@…` token under the
/// caret. See [`Tui::complete_path`]. False when the caret is not in one.
///
/// The token and what replaces it are the ones the classic screen uses
/// (`atomcode_capabilities::file_index`), so the two cannot come to disagree
/// about where a mention starts and ends: the whole token is replaced, bytes
/// after the caret included; a folder keeps its separator last so the menu
/// walks into it, and a file is finished with a space, so the next word is not
/// taken as more path.
fn put_path(m: &mut crate::moment::Moment, picked: &str) -> bool {
    use atomcode_capabilities::file_index::{
        detect_at_mention_range, format_at_mention_replacement,
    };
    let Some((at, end)) = detect_at_mention_range(&m.input, m.caret) else {
        return false;
    };
    let with = format_at_mention_replacement(picked.strip_prefix('@').unwrap_or(picked));
    m.input.replace_range(at..end, &with);
    m.caret = at + with.len();
    m.history_at = None;
    true
}

/// A contiguous insertion or deletion can edit the middle of a mention just
/// like its end. Compare at character boundaries so paths can contain Unicode.
fn same_mention_after_edit(previous: &str, current: &str) -> bool {
    let (shorter, longer) = if previous.len() <= current.len() {
        (previous, current)
    } else {
        (current, previous)
    };
    let edit_start = shorter
        .char_indices()
        .zip(longer.chars())
        .find_map(|((index, left), right)| (left != right).then_some(index))
        .unwrap_or(shorter.len());
    let edit_len = longer.len() - shorter.len();
    longer.get(edit_start + edit_len..) == shorter.get(edit_start..)
}

/// What follows a leading skill marker while a skill is being named.
///
/// Only the first character has this meaning. Once whitespace appears the
/// skill has been named and the rest is its task, so the discovery menu closes.
fn skill_prefix(input: &str) -> Option<&str> {
    let rest = atomcode_capabilities::skills::strip_skill_marker(input)?;
    (!rest.chars().any(char::is_whitespace)).then_some(rest)
}

/// Turn the composer spelling into the existing `/skills` gateway command.
/// Preserve secondary marked references: the shared gateway validates them all
/// before queuing, rather than silently treating an unknown name as task text.
fn skill_command(input: &str, known: impl FnOnce(&str) -> bool) -> Option<String> {
    let rest = atomcode_capabilities::skills::strip_skill_marker(input)?;
    let rest = rest.trim();
    let name = rest.split_whitespace().next()?;
    known(name).then(|| format!("/skills {rest}"))
}

/// What is on disk under `cwd` matching `prefix`, for the `@` menu.
///
/// IO, and deliberately here rather than in a module: a module may not touch
/// the world (`gates/tui-layers.sh`), and the composer's menu is filled by the
/// loop, which already reads the environment for the working directory.
///
/// A directory is listed with its separator so the next keystroke continues
/// into it. Bounded, because a repository root can hold thousands of entries
/// and a menu is a hint, not a file manager.
fn paths_under(
    index: &std::sync::Mutex<Option<(std::path::PathBuf, FileIndex)>>,
    cwd: &str,
    prefix: &str,
    project_dir_name: &str,
) -> Vec<crate::menu::Item> {
    let mut held = index.lock().expect("file index poisoned");
    let root = std::path::PathBuf::from(cwd);
    match held.as_ref() {
        // `/cd` moved the session. The index is walked from a root, so it is
        // pointed at the new one rather than rebuilt from scratch — and until
        // that walk lands, the shallow warm-up still answers.
        Some((at, built)) if *at != root => built.reset(root.clone()),
        Some(_) => {}
        None => {
            *held = Some((root.clone(), FileIndex::new(root.clone(), project_dir_name)));
        }
    }
    let Some((at, built)) = held.as_mut() else {
        return Vec::new();
    };
    *at = root;
    // The scope and the filter, split the way the engine splits them: what is
    // before the last `/` is where to look, what is after it is what to match.
    let (scope, filter) = atomcode_capabilities::file_index::split_token(prefix);
    built
        .filter(&scope, &filter)
        .into_iter()
        .map(|entry| {
            // `Entry::rel_path` already ends in `/` for a directory, which is
            // exactly what the next keystroke needs to continue into it.
            let value = format!("@{}", entry.rel_path);
            let item = crate::menu::Item::new(value, entry.rel_path.clone()).sigil("");
            if entry.is_dir {
                item.about(t(Msg::MenuFolder).into_owned())
            } else {
                item
            }
        })
        .collect()
}

/// The `/effort` rows the menu expands to for a given model: each level the
/// model exposes, then `default` (leave it to the endpoint). An EMPTY `levels`
/// — a model with no reasoning-effort control — yields only `default`, which is
/// the whole point of reading them from the description rather than a fixed set.
///
/// The order is the description's (already canonical); `default` is last so the
/// "no opinion" row sits at the bottom, under the concrete levels.
fn effort_menu_options(levels: &[String]) -> Vec<crate::command::CommandOption> {
    levels
        .iter()
        .map(|level| crate::command::CommandOption::new(level.clone(), t(Msg::EffortAbout)))
        .chain(std::iter::once(crate::command::CommandOption::new(
            "default",
            t(Msg::EffortDefaultAbout),
        )))
        .collect()
}

/// Lines panels and lists move per wheel event.
const WHEEL_LINES: i32 = 1;

/// Windows and HarmonyOS wheel notches need a larger step.
const CONVERSATION_WHEEL_LINES: i32 = if cfg!(any(windows, target_env = "ohos")) {
    3
} else {
    1
};

/// How close two presses on the same cell must be to count as a double- (then
/// triple-) click. 400ms is the common desktop default — long enough for a
/// deliberate second tap, short enough that two separate clicks are not fused.
/// How long this launch's notices wait for the welcome to be drawn before they
/// are said without it (`OpeningNotices`). The welcome normally comes within
/// a frame or two of the agent describing itself; this is for a launch where it
/// does not come at all.
const OPENING_NOTICE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

const MULTI_CLICK: std::time::Duration = std::time::Duration::from_millis(400);
const RESUME_PREVIEW_DELAY: std::time::Duration = std::time::Duration::from_millis(120);

/// The ways out of a policy intervention, as a person reads them.
///
/// The intervention's own list, in its order: the kernel says which apply, and
/// offering one it did not name would be offering something that will be
/// refused. The words are the same ones the `policy` command takes (M5.5), so
/// what a person picks is what gets run.
fn policy_options(
    intervention: &atomcode_kernel::event::PolicyIntervention,
) -> Vec<atomcode_harness::seams::Answer> {
    use atomcode_kernel::event::PolicyRecoveryAction as A;
    intervention
        .actions
        .iter()
        .filter_map(|action| match action {
            // The four words are the product's: the other front end offers the
            // same four ways out of the same intervention, and two wordings for
            // one choice is how a person comes to think they are two choices.
            A::CompleteExternally => Some(("done", pt(PMsg::PolicyRecoveryComplete))),
            A::SkipStep => Some(("skip", pt(PMsg::PolicyRecoverySkip))),
            A::ViewSafeInstructions => Some(("how", pt(PMsg::PolicyRecoveryInstructions))),
            A::EndTask => Some(("end", pt(PMsg::PolicyRecoveryEnd))),
            // A way out added since this screen was written: left out rather
            // than guessed at — an unlabelled row is one nobody can choose on
            // purpose.
            _ => None,
        })
        .map(|(value, label)| {
            atomcode_harness::seams::Answer::labelled(value.to_string(), label.to_string())
        })
        .collect()
}

/// Answer the password prompts `sudo` and `ssh` make, for as long as the screen
/// is up.
///
/// `sudo` and `ssh` read a password from the tty — and this screen owns the tty,
/// so a `sudo` inside a tool call waits forever for keys it will never get. Both
/// programs prefer an `*_ASKPASS` helper when one is set; the `bash` tool sets
/// those for every child it spawns, and this is the other end: the server they
/// reach, and a modal that asks the person.
///
/// What comes back is returned rather than dropped: the guard removes the socket,
/// and the pump ends with it. A screen that has gone away must not keep a socket
/// that promises an answer.
#[cfg(unix)]
fn serve_askpass(
    host: Arc<crate::host::Host>,
    wake: mpsc::UnboundedSender<Wake>,
    home_dir_name: &str,
) -> Option<atomcode_capabilities::askpass::server::AskpassServerGuard> {
    use atomcode_capabilities::askpass;

    // Five minutes, as the cache was built for: long enough that a `sudo` per
    // tool call in one stretch of work asks once, short enough that a screen
    // left open overnight does not still hold it.
    let cache = Arc::new(askpass::cache::PasswordCache::new(
        std::time::Duration::from_secs(300),
    ));
    let (mut env, prompts, guard) = askpass::server::start(cache, home_dir_name).ok()?;
    // Without the wrapper script there is nothing for sudo to exec, so the env
    // is left unset and the whole thing degrades to what it is today: no
    // askpass. Degrading beats a half-set environment that sends sudo to a
    // script that is not there.
    let script = std::env::current_exe().ok().and_then(|exe| {
        env.sock_path
            .parent()
            .and_then(|dir| askpass::wrapper::write_askpass_script(&exe, dir).ok())
    })?;
    env.askpass_script = script;
    askpass::set_env(env);
    tokio::spawn(answer_prompts(host, wake, prompts));
    Some(guard)
}

/// Put each prompt on the composer's line and hand back what the person typed.
///
/// Split from [`serve_askpass`] so it can be judged without a socket: what is
/// worth judging is that a prompt reaches the field, that the answer reaches the
/// one waiting for it, and that esc reaches them as a refusal.
#[cfg(unix)]
async fn answer_prompts(
    host: Arc<crate::host::Host>,
    wake: mpsc::UnboundedSender<Wake>,
    mut prompts: tokio::sync::mpsc::Receiver<atomcode_capabilities::askpass::server::AskpassPrompt>,
) {
    while let Some(prompt) = prompts.recv().await {
        // Not a modal: a password is typed, and what a person types belongs on
        // the line they type on — the same place `atomcode-tuix` asks for it.
        // The reply travels with it, so `None` reaches the asking program as a
        // refusal however the prompt ends. See `crate::secret`.
        host.ask_secret(&prompt.prompt, prompt.reply);
        // The prompt arrives while nothing else is waking the loop: a turn is
        // running and the screen is idle between frames.
        if wake.send(Wake::Fact).is_err() {
            break;
        }
    }
}

/// How often a screen on which nothing moves is still looked at: the mouse mode
/// said again, the branch and the date read, the allowance asked for when due.
pub const IDLE_LOOK: std::time::Duration = std::time::Duration::from_secs(1);

/// The least time between two questions about the allowance.
///
/// The question costs a round trip on the account, so it is asked after a
/// turn — or, on an idle heartbeat, while the row actually shows a badge at
/// or past the near threshold (the idle re-ask that lets a mid-window
/// refresh reach the row). The one immediate recheck a turn can trigger
/// fires while the row already shows a badge that has hit 100% (the first
/// sign of an early reset), not for a fresh or unrendered figure. The
/// throttle is also RESET — the next ask fires at once — when the model or
/// provider changes: the cached figure is dropped, so it cannot answer for
/// the new provider. The number is the one `atomcode-tuix` settled on.
pub const ALLOWANCE_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Give slow host replies time to land beyond one polling interval.
const ALLOWANCE_HOST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Drops an ask's in-flight count whenever its spawned task ends — landed,
/// failed, superseded or timed out — so the next beat may ask again whatever
/// path the task took.
struct AskDone(Arc<AtomicU64>);

impl Drop for AskDone {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Where a key goes while an approval or question panel waits: the panel, or —
/// when the composer is still on screen AND holds text the person was
/// mid-typing — the composer, so the tail of an interrupted IME composition
/// cannot be mistaken for an answer to a question nobody has read.
pub enum AskKeyRoute {
    Panel,
    Composer(char),
}

/// Keep plain text going into a visible draft. The ask handler owns digits
/// and navigation, and applies the appropriate rules to the pending request.
pub fn route_ask_key(
    input_holds_text: bool,
    composer_hidden: bool,
    press: &crate::surface::KeyPress,
) -> AskKeyRoute {
    use crate::surface::{Key, Mods};
    if composer_hidden {
        // The composer has stepped aside for the panel: typing into the field
        // would be writing where nobody looks. The panel takes the key — its
        // typing rows live on characters.
        return AskKeyRoute::Panel;
    }
    let typed = match &press.key {
        Key::Char(c) if press.mods == Mods::NONE || press.mods == Mods::SHIFT => {
            (!c.is_ascii_digit()).then_some(*c)
        }
        _ => None,
    };
    match (input_holds_text, typed) {
        (true, Some(c)) => AskKeyRoute::Composer(c),
        _ => AskKeyRoute::Panel,
    }
}

/// The most lines of history to bring in from this project's other sessions.
///
/// The number the other front end settled on for its own history file. This is
/// a list walked with one key, so what is past a couple of hundred is past
/// finding this way.
pub const HISTORY_MOST: u32 = 200;

/// How many wakes are answered before a frame is owed regardless.
///
/// The loop paints when the queue has run dry, so a burst of wakes — a turn
/// committing a fact per token, and the handle saying a second thing about each
/// one — is one repaint instead of one per token. This is what stops a producer
/// that refills the queue as fast as the loop drains it from holding the screen
/// without ever showing it: coalescing is a reason not to redraw each wake, not
/// a reason never to redraw.
const COALESCE_LIMIT: usize = 256;

/// How long the tip row holds "the connection check failed". Longer than an
/// ordinary notice: it arrives seconds after the save, on its own, and is the one
/// line that says a just-saved account will not work.
const PROBE_NOTICE_MS: u64 = 10_000;

/// What woke the loop up.
/// Ask the host where `session` works — `None` when it cannot say, or does not
/// within a moment. Awaited *before* the session is followed: its facts start
/// arriving the instant it is, and what they draw (a resumed session's shell
/// rows, its welcome) has to be drawn against the right directory the first
/// time, because settled rows are not drawn again.
async fn session_dir_of(client: &AgentClient, session: &str) -> Option<String> {
    let control = client.control()?;
    let asked = control.call(HostCommand::Context {
        session: session.to_string(),
        prompt: false,
    });
    match tokio::time::timeout(std::time::Duration::from_secs(2), asked).await {
        Ok(Ok(HostReply::Context { working_dir, .. })) if !working_dir.is_empty() => {
            Some(working_dir)
        }
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct ApprovalInput {
    presentation: crate::ask::PresentedApproval,
    frame: u64,
}

impl ApprovalInput {
    fn for_input(self, input: &Input, current: Self) -> Option<crate::ask::PresentedApproval> {
        if self.presentation.id != current.presentation.id {
            return None;
        }
        match input {
            Input::Mouse(..) if self.frame != current.frame => None,
            Input::Key(press)
                if press.key == crate::surface::Key::Enter
                    && self.presentation.selected != current.presentation.selected =>
            {
                None
            }
            _ => Some(self.presentation),
        }
    }
}

/// Switch the session to `id`, then set the reasoning level — the same two
/// commands a person would type, each answered on its own.
///
/// Two dispatches rather than one `/model <id> <level>`: that command answers
/// for both halves at once, so a refused level reads as a refused switch while
/// the session is already on the new model. The level is the draft's, else
/// `default` — explicit either way, so switching never asks a second time.
async fn switch_and_set_level(
    commands: &crate::command::Commands,
    ctx: &Context,
    id: &str,
    effort: Option<&str>,
) -> SwitchResult {
    use crate::command::Outcome;
    let model = match commands.dispatch(&format!("/model {id}"), ctx).await {
        Outcome::Refused(why) => Err(why),
        Outcome::Said(said) => Ok(said),
        // The switch went through and the command offered the model's levels:
        // the level is set below, so only its words are kept — the host's note
        // with them, which would otherwise be lost.
        Outcome::Do(Action::PickEffort { note, .. }) => Ok(match note {
            Some(note) => format!("{}\n{note}", t(Msg::ModelSet { wanted: id })),
            None => t(Msg::ModelSet { wanted: id }).into_owned(),
        }),
        _ => Ok(t(Msg::ModelSet { wanted: id }).into_owned()),
    };
    if model.is_err() {
        return SwitchResult {
            model,
            effort: None,
        };
    }
    let level = effort.unwrap_or("default");
    let effort = match commands.dispatch(&format!("/effort {level}"), ctx).await {
        Outcome::Refused(why) => Err(why),
        Outcome::Said(said) => Ok(said),
        _ => Ok(String::new()),
    };
    SwitchResult {
        model,
        effort: Some(effort),
    }
}

/// What to say about a switch: both halves, and whether it is a refusal.
///
/// A refused level after a good switch is said after what the switch said —
/// its words left as they are, alias and host note included — as one more
/// line about the level alone, so the two never name the model twice.
pub(crate) fn switch_said(result: &SwitchResult) -> (String, bool) {
    let mut lines: Vec<String> = Vec::new();
    let mut refused = false;
    match &result.model {
        Ok(said) => lines.push(said.clone()),
        Err(why) => {
            lines.push(why.clone());
            refused = true;
        }
    }
    match &result.effort {
        Some(Ok(said)) => lines.push(said.clone()),
        Some(Err(why)) => {
            lines.push(t(Msg::ProviderEffortFailed { why }).into_owned());
            refused = true;
        }
        None => {}
    }
    lines.retain(|line| !line.is_empty());
    (lines.join("\n"), refused)
}

/// The add-and-use an add carries: which claim it took, from which opening of
/// the panel, for which session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderClaim {
    request: u64,
    instance: u64,
    session: String,
}

/// What switching to a just-added model said, in its two halves: the switch,
/// and the reasoning level set after it. Kept apart because a refused level
/// is not a refused switch — the session is on the new model either way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SwitchResult {
    /// What switching said (the host's note included), or why it was refused.
    pub model: Result<String, String>,
    /// What setting the level said (its note included), or why it was refused.
    /// `None` when the switch itself was refused.
    pub effort: Option<Result<String, String>>,
}

enum Wake {
    /// tmux was asked again whether the mouse may be ours.
    TmuxMouse,
    ResumeList {
        request: u64,
        session: String,
        result: Result<crate::resume::ResumeView, String>,
    },
    History {
        session: String,
        request: u64,
        initial: bool,
        cursor: Option<atomcode_kernel::session::history::Cursor>,
        result: Result<HostReply, atomcode_host_api::HostError>,
    },
    Copied {
        session: String,
        message: String,
    },
    Fact,
    ProviderModelsEnriched {
        original: crate::providers::Step,
        drafts: Vec<crate::providers::ModelDraft>,
        before: Option<crate::providers::Panel>,
        after: Option<crate::providers::Panel>,
        session: String,
        /// The account's generation when the add was sent
        /// (`Host::provider_generation`).
        generation: u64,
        claim: Option<ProviderClaim>,
    },
    /// An add-and-use's switch came back.
    ProviderSwitched {
        claim: ProviderClaim,
        account: String,
        id: String,
        result: SwitchResult,
    },
    SessionReferences,
    Foreground {
        request: u64,
        session: String,
        target: String,
    },
    ForegroundFailed {
        request: u64,
        target: String,
        error: atomcode_host_api::HostError,
    },
    /// Something came back over the connection: a fact, a turn boundary, a
    /// question, what the agents are.
    Event(AgentEvent),
    /// The host replaced the session.
    Host(HostEvent),
    Input(Input),
    InputOverApproval(Input, ApprovalInput),
    /// An action from somewhere other than a key — a command, for now.
    Act(Action),
    /// A command the far end (phone, browser) asked this screen to run.
    Remote(String),
    /// A modal closed with this.
    Chose(Option<String>),
    /// Try again to bring a background session's question forward: a fetch
    /// ended without showing one while something may still be waiting
    /// (`Tui::pour_bg_question`).
    PullBgQuestion,
    Tick,
    /// A drag held still at the conversation's edge is due one more row. Its
    /// own beat rather than a `Tick`: a tick moves the animations and re-says
    /// the mouse mode, and neither should run faster because a drag is held.
    EdgeScroll,
    Closed,
    TerminalInputFailed(String),
}

/// The scrollbar is screen policy. The old knob — `mascot = true` — is now
/// `[[insert]] name = "tui-panel-mascot"`, which is the point: a panel is a row,
/// not a boolean on somebody else's row.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    #[serde(default)]
    scrollbar: crate::moment::ScrollbarMode,
    #[serde(default = "default_diff_wrap")]
    wrap_diff: bool,
    /// A holiday decoration to show whatever the date, for looking at it.
    #[serde(default)]
    festive: Option<crate::festive::Season>,
}

fn default_diff_wrap() -> bool {
    true
}
impl Default for Row {
    fn default() -> Self {
        Self {
            scrollbar: Default::default(),
            wrap_diff: true,
            festive: None,
        }
    }
}

/// Whether a fact is the line a turn opens with on screen — what the working
/// line, armed at `TurnStarted`, waits for so it never draws above it.
///
/// A person's message, normally, or the model's first word for a turn nobody
/// typed. And a report coming home — a background session's result or a team
/// member's — which opens a turn of its own on the lead: waiting for the
/// model's first word there left the screen with no working line for as long
/// as the model thought before answering (a minute, reported, of nothing
/// moving under "后台「…」的结果回来了").
///
/// But only a report that opened the turn itself. One that arrived as a
/// person stopped the last turn is kept and written at the start of the next —
/// ahead of the person's own message, when it is the person who starts it —
/// and the line must not come up above that message. `person_coming(turn)`
/// says a message of theirs is on its way into that turn: sent and not taken
/// yet, or taken by it already.
fn opens_a_turn_on_screen(
    fact: &atomcode_kernel::session::SessionEvent,
    person_coming: impl Fn(u64) -> bool,
) -> bool {
    use atomcode_kernel::session::{InjectionOrigin, SessionEvent};
    match fact {
        SessionEvent::UserMessage { .. } | SessionEvent::AssistantMessage { .. } => true,
        SessionEvent::Injected {
            origin: InjectionOrigin::Peer { .. },
            turn,
            ..
        } => !person_coming(*turn),
        _ => false,
    }
}

/// How long a turn has to run for its end to get a recap on that alone.
const RECAP_AFTER: std::time::Duration = std::time::Duration::from_secs(120);

/// Whether a turn that ended by itself gets a `※ recap:` line: the person
/// looked away while it ran, or it ran two minutes or more, or what it said
/// ran past a screenful — the turns a person comes back to rather than watched.
/// Any other turn ends without one: a line under every answer would be noise.
fn wants_recap(
    ran: Option<std::time::Duration>,
    away: bool,
    reply_rows: usize,
    screen: u16,
) -> bool {
    away || ran.is_some_and(|ran| ran >= RECAP_AFTER) || reply_rows > screen as usize
}

/// About how many rows `text` takes at a width of `w` — enough to tell "fits
/// on a screen" from "does not".
fn reply_rows(text: &str, w: u16) -> usize {
    let room = (w as usize).saturating_sub(2).max(1);
    text.lines()
        .map(|line| crate::width::str_width(line).div_ceil(room).max(1))
        .sum()
}

/// A member of the session on screen, as its events have told it.
#[derive(Clone)]
struct Member {
    name: String,
    status: AgentStatus,
    /// Turns it has opened while watched.
    turns: u64,
    /// Stopped and gone from the registry: kept, so it can still be looked at.
    gone: bool,
    /// What it is listed as when its name is a minted id — a subagent's
    /// description ([`AgentDescription::label`]).
    label: Option<String>,
    /// The time it has worked, turn after turn — idle gaps not counted — and
    /// when the turn it is in now began.
    worked: Option<std::time::Duration>,
    since: Option<std::time::Instant>,
    /// Its context size, from its newest reply.
    tokens: u32,
}

impl Member {
    fn new(name: String, label: Option<String>, gone: bool) -> Self {
        Self {
            name,
            status: AgentStatus::Idle,
            turns: 0,
            gone,
            label,
            worked: None,
            since: None,
            tokens: 0,
        }
    }
}

/// Every member this screen has heard of, stopped ones included.
///
/// A trait, and a seam, because `/agents` lists them: a command reaches the
/// tree's services rather than the screen (`docs/adr/0021`), and the roster is
/// the screen's, so the screen is what hands it over. The lead is not one of
/// them — it is the session itself.
pub trait TeamRoster: Send + Sync {
    /// Name, session id, and whether it has stopped, in name order.
    fn members(&self) -> Vec<(String, String, bool)>;
}

plexus_service!(TeamRosterSvc => dyn TeamRoster, "tui-team-roster", Seam, "Every member this screen has heard of, stopped ones included");

/// The members, by session id, as the connection's events described them.
///
/// Shared behind a lock rather than folded into the `Moment`, because the panel
/// and `/agents` ask different questions of it: the panel wants what is running
/// *now*, and this wants everything that has ever been on the team. The moment
/// holds the first — see `refresh_members` — and this holds both.
#[derive(Default)]
pub struct Roster(Mutex<BTreeMap<String, Member>>);

impl Roster {
    fn note(&self, session: &str, member: Member) {
        self.0
            .lock()
            .expect("roster poisoned")
            .insert(session.to_string(), member);
    }
    /// It stopped. The entry stays: its log is still there to read, and
    /// `/agents` is how a person reaches it (`docs/adr/0023` §5).
    fn mark_gone(&self, session: &str) -> bool {
        self.0
            .lock()
            .expect("roster poisoned")
            .get_mut(session)
            .map(|member| member.gone = true)
            .is_some()
    }
    /// Running a turn right now — and not stopped, since a member that has
    /// stopped runs nothing.
    fn is_working(&self, session: &str) -> bool {
        self.0
            .lock()
            .expect("roster poisoned")
            .get(session)
            .is_some_and(|member| member.status != AgentStatus::Idle && !member.gone)
    }
    /// Its status moved. A member that goes to working has opened a turn.
    /// `true` when there was such a member.
    fn set_status(&self, session: &str, status: AgentStatus) -> bool {
        match self.0.lock().expect("roster poisoned").get_mut(session) {
            Some(member) => {
                if status == AgentStatus::Working && member.status != AgentStatus::Working {
                    member.turns += 1;
                    member.since = Some(std::time::Instant::now());
                    member.worked.get_or_insert_default();
                }
                if status == AgentStatus::Idle {
                    if let (Some(worked), Some(since)) = (&mut member.worked, member.since.take()) {
                        *worked += since.elapsed();
                    }
                }
                member.status = status;
                true
            }
            None => false,
        }
    }
    /// What it is listed as, when that is a label rather than its name.
    fn label_of(&self, session: &str) -> Option<String> {
        self.0
            .lock()
            .expect("roster poisoned")
            .get(session)
            .and_then(|member| member.label.clone())
    }
    /// Its newest reply's context size.
    fn used(&self, session: &str, tokens: u32) {
        if let Some(member) = self.0.lock().expect("roster poisoned").get_mut(session) {
            member.tokens = tokens;
        }
    }
    /// Every member, as `MemberNow` — what the team panel is drawn from.
    fn moment_members(&self) -> Vec<crate::moment::MemberNow> {
        use crate::moment::{Activity, MemberNow};
        let mut out: Vec<MemberNow> = self
            .0
            .lock()
            .expect("roster poisoned")
            .iter()
            .map(|(session, member)| MemberNow {
                name: member.name.clone(),
                activity: match member.status {
                    AgentStatus::Idle => Activity::Idle,
                    AgentStatus::Working => Activity::Working,
                    AgentStatus::Stopping => Activity::Stopping,
                },
                turn: member.turns,
                session: session.clone(),
                gone: member.gone,
                label: member.label.clone(),
                elapsed: member.worked.map(|worked| {
                    worked + member.since.map_or_else(Default::default, |s| s.elapsed())
                }),
                tokens: member.tokens,
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
    fn clear(&self) {
        self.0.lock().expect("roster poisoned").clear();
    }
    /// A member, for a test that wants one without driving a whole connection
    /// through `AgentAdded`.
    #[cfg(test)]
    pub(crate) fn note_for_test(&self, session: &str, name: &str, gone: bool) {
        self.note(session, Member::new(name.to_string(), None, gone));
    }
}

impl TeamRoster for Roster {
    fn members(&self) -> Vec<(String, String, bool)> {
        let mut out: Vec<(String, String, bool)> = self
            .0
            .lock()
            .expect("roster poisoned")
            .iter()
            .map(|(session, member)| (member.name.clone(), session.clone(), member.gone))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

/// The shortest screen the welcome block is decorated on.
const FESTIVE_MIN_ROWS: u16 = 30;

/// Cached metadata for asynchronous session reference discovery.
#[derive(Default)]
struct SessionSuggestions {
    entries: Vec<SessionSuggestion>,
    checked: Option<std::time::Instant>,
    loading: bool,
}

struct SessionSuggestion {
    entry: atomcode_capabilities::session::CatalogEntry,
    preview: Option<String>,
}

impl SessionSuggestion {
    fn scan(root: &std::path::Path) -> Vec<Self> {
        use atomcode_capabilities::session::{reference, SessionManager, SessionMeta};

        let mut candidates: Vec<_> = SessionManager::scan_catalog(root)
            .entries
            .into_iter()
            .filter(reference::available)
            .map(|entry| Self {
                entry,
                preview: None,
            })
            .collect();
        // The catalog is newest first. Cap preview reads per refresh.
        for candidate in candidates
            .iter_mut()
            .filter(|candidate| {
                let entry = &candidate.entry;
                entry.name.trim().is_empty()
                    || SessionMeta::name_needs_fallback(&entry.name, &entry.id)
            })
            .take(200)
        {
            let entry = &candidate.entry;
            candidate.preview = SessionManager::with_root(root.join(&entry.project_bucket))
                .first_prompt_preview(&entry.id)
                .ok()
                .flatten();
        }
        candidates
    }

    fn label(&self) -> &str {
        self.preview.as_deref().unwrap_or_else(|| {
            let name = self.entry.name.trim();
            if name.is_empty() {
                &self.entry.id
            } else {
                name
            }
        })
    }
}

/// Own and abort superseded panel reads.
struct McpReadJob(tokio::task::JoinHandle<()>);
impl Drop for McpReadJob {
    fn drop(&mut self) {
        self.0.abort();
    }
}
struct McpReadFlight {
    host: Arc<Host>,
    request: crate::mcp::Request,
}
impl Drop for McpReadFlight {
    fn drop(&mut self) {
        self.host.mcp_read_done(&self.request);
    }
}

/// The assembled UI. Public so a test can drive exactly what ships.
pub struct Tui {
    mcp_read: Mutex<Option<McpReadJob>>,
    client: Arc<AgentClient>,
    host: Arc<Host>,
    keys: Arc<Keys>,
    surface: Arc<dyn Surface>,
    /// Set when the loop starts. A command runs against the tree, and the tree
    /// is not known until then.
    ctx: Mutex<Option<Context>>,
    wake: Mutex<Option<mpsc::UnboundedSender<Wake>>>,
    /// When the allowance was last asked about and whether it was a forced
    /// refresh after a successful turn with a full quota badge. The idle
    /// heartbeat's re-ask (while a badge is on the row) goes through the
    /// same throttle, so this timestamp covers both askers.
    allowance_checked: Mutex<Option<(tokio::time::Instant, bool)>>,
    /// Invalidates replies from replaced models and superseded quota requests.
    allowance_generation: Arc<AtomicU64>,
    /// The oldest ask in the current run of failed asks: every ask after the
    /// last one that answered has failed, so a reply from before the run is
    /// still the freshest data the page has seen and is allowed to land
    /// instead of being retired with the rest. A landing reply or a model
    /// switch ends the run. (An empty window is a successful answer — it
    /// clears the badge — not a failure.)
    failed_generation: Arc<AtomicU64>,
    /// The generation of the figures that last landed: a pre-failure reply is
    /// only the freshest data in hand while it is newer than what the row
    /// already shows. A landing reply moves it.
    allowance_figures_generation: Arc<AtomicU64>,
    /// How many allowance asks are in flight. Idle asks ride the current
    /// generation instead of bumping it, so a second ask of the same
    /// generation — an idle beat racing a turn-end ask — could land out of
    /// order: the beat holds off until every in-flight ask is done. The ask
    /// itself is wrapped in a budget timeout, so a host that never answers
    /// still ends its task and the count cannot stick.
    allowance_asks_out: Arc<AtomicU64>,
    /// Whether the "out of quota — here is `/openrouter`" line has been said.
    /// Once per screen: the account stays out until the window turns over, and a
    /// line that came back every turn would be one more thing to read past.
    allowance_nudged: Arc<AtomicBool>,
    /// Whether "this turn's reasoning is hidden — ctrl-o" has been said. Once
    /// per screen, for the reason `allowance_nudged` is: it is news the first
    /// time, and after that it is one more line to read past.
    reasoning_hinted: AtomicBool,
    /// When the Usage page was last asked about.
    ///
    /// Two askers, one throttle: a person opening the page (or switching onto
    /// it) asked for it and is never held back, while the re-ask a turn ends
    /// with rides [`ALLOWANCE_EVERY`] for the reason the badge's idle beat
    /// does — the answer is the same figures, and a burst of turns is one
    /// question rather than one per turn.
    usage_checked: Mutex<Option<tokio::time::Instant>>,
    /// How many Usage-page asks are out, so the beat does not ask over one.
    ///
    /// An ask that rides the current generation would otherwise land out of
    /// order with its twin — the reason `allowance_asks_out` exists for the
    /// badge, mirrored here because the page re-asks on the same kind of beat.
    usage_asks_out: Arc<AtomicU64>,
    /// Invalidates a Usage reply that a newer ask has already superseded, and
    /// keeps a late answer for a session this screen has left off the page: the
    /// page draws one session's figures, and the turn-end re-ask means a reply
    /// can now arrive while the person is elsewhere.
    usage_generation: Arc<AtomicU64>,
    /// Which of the questions this screen put up have stopped waiting without
    /// it — see [`crate::ask::Ledger`].
    asks_ledger: Mutex<crate::ask::Ledger>,
    /// Whether this project's older sessions have been folded into the history
    /// yet. Once per screen.
    history_asked: Mutex<bool>,
    /// The walked file tree behind the `@` menu, and the root it was walked
    /// from.
    ///
    /// **The same index the product's own file search uses**
    /// (`atomcode_capabilities::file_index`, shared with the daemon's
    /// `/fs/search` that powers the webui picker) — so what this menu offers,
    /// what the webui offers and what the tools can see are one answer. A
    /// second walk here would be a second set of rules about what counts as a
    /// file in this project, and they would disagree on the day somebody edits
    /// a `.gitignore`.
    ///
    /// Behind a `Mutex` because the index is `RefCell` inside: it is built for
    /// one owner, and this is that owner. The root travels with it so a `/cd`
    /// re-points it rather than silently answering from the old tree.
    files: Mutex<Option<(std::path::PathBuf, FileIndex)>>,
    mention_kind: Mutex<u8>,
    /// The `@` token the person dismissed with Esc, by its byte offset and
    /// text: the menu stays away from that token — including as more of its
    /// text is typed — until the caret leaves it or the token is replaced.
    mention_declined: Mutex<Option<(usize, String)>>,
    session_references: Arc<Mutex<SessionSuggestions>>,
    /// Where the button went down, so a release can tell a click from a drag.
    pressed_at: Mutex<Option<(u16, u16)>>,
    scroll_drag: Mutex<Option<crate::scrollbar::Drag>>,
    copy_worker: Mutex<Option<std::sync::mpsc::SyncSender<(String, String, String)>>>,
    /// The newest turn a message this screen sent was taken by
    /// (`AgentEvent::Accepted`): a report folded into that turn is not what
    /// opened it — see [`opens_a_turn_on_screen`].
    person_turn: Mutex<Option<u64>>,
    /// What a `※ recap:` is decided from ([`Tui::maybe_recap`]): when the
    /// lead's turn on screen began, whether the window lost focus during it,
    /// and the last thing it said. `recaps` is bumped by every new turn and
    /// switch, so a recap that comes back after one is dropped.
    turn_began: Mutex<Option<std::time::Instant>>,
    away_this_turn: std::sync::atomic::AtomicBool,
    last_reply: Mutex<String>,
    recaps: Arc<std::sync::atomic::AtomicU64>,
    /// The side call a recap is waiting on, aborted when it stops being wanted
    /// so a dropped recap is not one still paid for.
    recap_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Whether the window has focus, as the terminal last said — so a turn
    /// that starts while the person is already elsewhere counts as unwatched.
    focused: std::sync::atomic::AtomicBool,
    /// The conversation selection a plain press set aside while it waits to
    /// learn what it is (`Tui::click_extends`): released where it went down,
    /// it was a click and this is carried on to it; dragged, it was a new
    /// selection and this is dropped.
    extend_on_release: Mutex<Option<crate::moment::StreamSelection>>,
    /// The last press's time, cell, and how many presses have landed on that
    /// cell in a row — so a second press within the window is a double-click
    /// (word) and a third a triple-click (line). The app reproduces what taking
    /// the mouse for drag-select took from the terminal.
    click_streak: Mutex<Option<ClickStreak>>,
    /// The session's members, by session id — stopped ones included, so
    /// `/agents` can still reach their logs. Shared with the tree as an
    /// `Arc`, because that seam is how a command reads it.
    members: Arc<Roster>,
    /// What this screen last told the terminal the window is called, so a
    /// frame that changes nothing writes nothing.
    named: Mutex<Option<String>>,
    /// Private previews keyed by exact content, independent of attachment numbers.
    /// Retained files are removed when the TUI drops them.
    image_files: Mutex<
        Vec<(
            atomcode_kernel::message::ImageContent,
            tempfile::NamedTempFile,
        )>,
    >,
    /// What a click hands a picture or a link to: this machine's desktop.
    ///
    /// [`LocalOpener`](atomcode_capabilities::tools::LocalOpener) directly, not
    /// the `OpenerSvc` seam (see [`Tui::preview_image`]); a field so a test can
    /// see what a click opened without a browser coming up.
    opener: Arc<dyn atomcode_capabilities::tools::Opener>,
    /// Every press of the button, counted — so a click on a link can wait out
    /// the double-click window and stand down if a second press came, which is
    /// the person selecting the address to copy it rather than opening it.
    presses: Arc<AtomicU64>,
    /// How many provider checks have been started, so one that lands after a
    /// later save is dropped rather than said (see [`Tui::say_when_probed`]).
    probes: Arc<std::sync::atomic::AtomicU64>,
    /// The selection id the last model write landed under, for the switch an
    /// add-and-use makes after it: the id the port answered with, never one
    /// looked up again by account and name.
    last_added: Mutex<Option<String>>,
    /// A foreground switch chosen through Team → background panel, until the host
    /// confirms which session replaced the current one.
    pending_background_switch: Mutex<Option<PendingBackgroundSwitch>>,
    background_switching: AtomicU64,
    background_switch_requests: AtomicU64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingBackgroundSwitch {
    target: String,
    return_to: String,
    label: String,
}

#[async_trait]
impl UserInterface for Tui {
    fn describe(&self) -> String {
        format!("full-screen terminal on {}", self.surface.describe())
    }

    /// Run a slash command the way a person typing it would — the screen's own
    /// dispatch, with its own context and its own delivery of what it said.
    ///
    /// A no-op before the loop is up: there is no tree to run against yet,
    /// which is the honest answer rather than a queued one.
    fn run_slash(&self, line: &str) {
        self.run_command(line);
    }

    /// A line the person should read, into the conversation.
    ///
    /// The same block a command's answer becomes (`CommandSaid`), so it scrolls,
    /// folds and is dumped on exit with everything else. That is what lets a row
    /// talk *while* it works — a login's QR code, URL and each step — instead of
    /// holding it all for a modal the person has to read before it closes.
    fn say(&self, text: &str) {
        Tui::say(self, text);
        // Written from off the loop, so ask for the frame the same way anything
        // else outside it does (`deliver` does the same after a command
        // answers): without this the line sits there unpainted until the next
        // keystroke.
        let sender = self.wake.lock().expect("wake poisoned").clone();
        if let Some(sender) = sender {
            let _ = sender.send(Wake::Fact);
        }
    }

    fn show_qr(&self, data: &str) {
        Tui::show_qr(self, data);
        let sender = self.wake.lock().expect("wake poisoned").clone();
        if let Some(sender) = sender {
            let _ = sender.send(Wake::Fact);
        }
    }

    async fn run(&self, ctx: &Context, initial: Option<String>) -> Result<(), String> {
        let HostConnection {
            session,
            commands,
            events: mut agent_events,
            control,
        } = ctx
            .service::<ConnectionSvc>()
            .and_then(|slot| slot.take())
            .ok_or("no connection to an agent: the launcher provides `agent-connection`")?;
        let client = self.client.clone();
        let mut host_events = control.subscribe();
        // Kept before the connection takes it: the one question asked of the
        // host before a person has typed anything.
        let readiness = control.clone();
        let model_setup = ctx.service::<ModelSetupSvc>();
        // And the second one — which mode this session is in, which a host may
        // have set before this screen subscribed.
        let mode_of_session = control.clone();
        let work_control = control.clone();
        client.connect(commands, control);

        let (wake_tx, mut wake) = mpsc::unbounded_channel::<Wake>();
        let work_pump = tokio::spawn(watch_background_jobs(
            work_control,
            self.host.clone(),
            wake_tx.clone(),
        ));
        *client.history_sink.lock().expect("client poisoned") = Some(wake_tx.clone());
        // Started before anything can commit a fact, so the first turn's
        // opening reading is measured on the same clock as every later one.
        let clock = Clock::start();
        {
            // Where we are is environment, not a fact from the log — which is
            // what `Moment` is for. Read once here rather than per frame: a
            // `render` that called `current_dir()` would be doing I/O in a
            // function whose whole contract is purity.
            let mut m = self.host.moment.write().expect("moment poisoned");
            m.cwd = std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            // What the terminal can show, from the one row allowed to ask.
            // Without this every module renders against `Caps::default()` — a
            // dark, fully capable terminal — whatever the real one is, which is
            // how a light terminal ended up painted in a dark palette.
            m.caps = self.surface.caps();
            clock.stamp(&mut m);
        }
        *self.ctx.lock().expect("ctx poisoned") = Some(ctx.clone());
        *self.wake.lock().expect("wake poisoned") = Some(wake_tx.clone());

        // The settings rows, read once here: the title is written from
        // `name_the_window`, which runs every frame, and a row read per frame
        // would be a configuration file read per frame. Once at the start, and
        // again after every change the panel makes (`run_settings_key`), is
        // enough for the light — unlike the per-frame read, which would be
        // paying for a file nobody has necessarily touched.
        self.refresh_settings();

        // A question can arrive mid-turn, when nothing else is waking the loop.
        let (ask_tx, mut ask_rx) = mpsc::unbounded_channel::<()>();
        self.host.asks.notify_on(ask_tx);
        let asked = wake_tx.clone();
        let asks_pump = tokio::spawn(async move {
            while ask_rx.recv().await.is_some() {
                if asked.send(Wake::Fact).is_err() {
                    break;
                }
            }
        });

        // What the far end asks of this screen while the session is shared.
        // Only started when the launcher filled the seam: without it there is
        // no far end, which is the ordinary case (headless, ACP).
        let remote_pump = ctx.service::<RemoteSvc>().map(|remote| {
            let asked = wake_tx.clone();
            tokio::spawn(async move {
                while let Some(line) = remote.next().await {
                    if asked.send(Wake::Remote(line)).is_err() {
                        break;
                    }
                }
            })
        });

        // Everything the connection says. Content arrives as the session's facts
        // and is folded; the rest moves the status line, the members and the
        // questions.
        let said = wake_tx.clone();
        let events_pump = tokio::spawn(async move {
            while let Some(event) = agent_events.recv().await {
                if said.send(Wake::Event(event)).is_err() {
                    break;
                }
            }
            let _ = said.send(Wake::Closed);
        });
        let replaced = wake_tx.clone();
        let host_pump = tokio::spawn(async move {
            while let Some(event) = host_events.recv().await {
                if replaced.send(Wake::Host(event)).is_err() {
                    break;
                }
            }
        });

        // A password `sudo` or `ssh` wants, asked of the person instead of the
        // tty this screen owns (`docs/plans/2026-09-18-tui-panels-and-commands-inventory.md`
        // P0-1). Held to the end of this function: dropping the guard removes
        // the socket, so a screen that is gone stops answering.
        let dirs = ctx.service::<ProductDirsSvc>();
        if let Some(dirs) = dirs.as_ref() {
            let _ = self.host.dirs.set((**dirs).clone());
        }
        #[cfg(unix)]
        let _askpass = dirs.as_ref().and_then(|dirs| {
            serve_askpass(self.host.clone(), wake_tx.clone(), dirs.home_dir_name())
        });

        // Where it works, before its first fact: see `session_dir_of`.
        if let Some(dir) = session_dir_of(&client, &session).await {
            self.host.set_session_dir(&dir);
        }
        // The session on screen, from its first fact: a resumed session and a
        // live one produce the same picture, because the history is facts too.
        client.follow(&session);
        {
            let mut m = self.host.moment.write().expect("moment poisoned");
            m.lead = session.clone();
            m.viewing = session.clone();
            m.model_setup_required = model_setup.as_ref().is_some_and(|setup| setup.required());
        }

        // What the launcher has to say about this launch
        // (`content::OpeningNotices`).
        //
        // **Here and not beside the welcome below**, for two reasons. It must
        // not wait on the agent describing itself: a configuration file that
        // did not parse is exactly the launch where that description may never
        // arrive, and a notice nobody sees is the failure this closes. And it
        // must be said once per *launch* — `owes_opening` is raised again on
        // every session change, which is right for a welcome and wrong for
        // news about how the process started.
        //
        // The welcome owns the opening prefix, even if these launch notices
        // or paged history were rendered before its model became known.
        // The note for the welcome's foot goes to the first welcome only: it is
        // this launch's, and `owes_opening` comes round again per session.
        let mut welcome_note = ctx
            .service::<OpeningNoticesSvc>()
            .and_then(|notices| notices.welcome_note.clone());
        let launcher_note_pending = welcome_note.is_some();
        let native_mouse_notice = (!self.surface.mouse()).then(|| {
            t(if crate::tmux_mouse::left_to_terminal() {
                Msg::MouseDisabledByTmux
            } else if !crate::caps::mouse_reported() {
                Msg::MouseUnreportedAtStart
            } else if single_arrow_scroll_enabled() {
                Msg::MouseHandedBackArrowScrollAtStart
            } else {
                Msg::MouseHandedBackAtStart
            })
            .into_owned()
        });
        // Part of the welcome's foot, below cwd/model. Never emit a standalone
        // startup mouse message that could race ahead of the product header.
        if let Some(notice) = native_mouse_notice.as_deref() {
            welcome_note = Some(match welcome_note {
                Some(note) if !note.trim().is_empty() => format!("{notice}\n{note}"),
                _ => notice.to_string(),
            });
        }
        //
        // Held until the welcome has been drawn, and said right under it: drawn
        // the moment the screen came up, they stood above the welcome — the
        // first line of the screen a note about an untrusted plugin hook, over
        // the product's own banner. The welcome waits on the agent describing
        // itself, so the hold has a limit (`OPENING_NOTICE_WAIT`): a launch
        // whose agent never does — the config that did not parse may be why —
        // still gets its notices, where they always were.
        let mut opening_notices: Vec<String> = ctx
            .service::<OpeningNoticesSvc>()
            .map(|notices| {
                notices
                    .notices
                    .iter()
                    .filter(|line| !line.trim().is_empty())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let notices_held_since = tokio::time::Instant::now();
        let mut opening_events = Vec::new();
        {
            let wake = wake_tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(OPENING_NOTICE_WAIT).await;
                let _ = wake.send(Wake::Fact);
            });
        }
        let say_opening_notices = |notices: &mut Vec<String>| {
            if notices.is_empty() {
                return false;
            }
            let mut stream = self.host.stream.write().expect("stream poisoned");
            let mut writer = stream.writer("commands");
            for detail in notices.drain(..) {
                writer.emit(
                    crate::block::Coord::default(),
                    Arc::new(crate::content::NoticeBlock { detail }),
                );
            }
            true
        };

        // Whether the conversation still owes its first word. Answered in the
        // loop below rather than here, because the welcome names the session's
        // model, which arrives asynchronously as the `Described` off the
        // subscription just sent (`follow` above) — there is nothing to say yet
        // at this point.
        //
        // A paged bootstrap can precede the description. The stream reserves
        // its opening prefix when the model becomes known; later pages always
        // go below that prefix, independent of event arrival order.
        let mut owes_opening = true;
        // Panes are split and closed, and `mouse` flipped, while we run. A
        // split also resizes this pane, which asks at once: the drag that
        // selects in the new pane should not have to wait for the next beat.
        let ask_tmux = Arc::new(tokio::sync::Notify::new());
        if crate::tmux_mouse::inside() {
            let (wake, ask) = (wake_tx.clone(), ask_tmux.clone());
            let mut known = crate::tmux_mouse::left_to_terminal();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(TMUX_MOUSE_EVERY) => {}
                        _ = ask.notified() => {}
                    }
                    let Ok(left) = tokio::task::spawn_blocking(crate::tmux_mouse::refresh).await
                    else {
                        break;
                    };
                    let changed = std::mem::replace(&mut known, left) != left;
                    if wake.is_closed() || (changed && wake.send(Wake::TmuxMouse).is_err()) {
                        break;
                    }
                }
            });
        }
        let mut setup_opening: Option<crate::module::Opening> = None;

        // Input comes from the surface when it has its own — that is what a
        // headless run is — and from the terminal otherwise.
        let keys_tx = wake_tx.clone();
        let presented_approval = Arc::new(Mutex::new(None));
        let input_approval = presented_approval.clone();
        let reader = match self.surface.take_input() {
            Some(mut scripted) => tokio::spawn(async move {
                while let Some(input) = scripted.recv().await {
                    if keys_tx
                        .send(input_wake(
                            input,
                            *input_approval.lock().expect("approval poisoned"),
                        ))
                        .is_err()
                    {
                        break;
                    }
                }
            }),
            None => {
                let surface = self.surface.clone();
                tokio::spawn(async move {
                    read_input(
                        keys_tx,
                        move || !surface.mouse(),
                        move || *input_approval.lock().expect("approval poisoned"),
                    )
                    .await
                })
            }
        };
        // Keep the existing transient hint too; the welcome carries the durable
        // startup explanation even when another tip replaces this one.
        if let Some(tip) = native_mouse_notice {
            self.host.say_for(tip, false, MOUSE_NOTICE_MS * 2);
        }

        // Before anything is typed: would a turn be taken at all?
        //
        // The gap this closes: this front end used to find out that there is no
        // provider by submitting a turn and getting an error back — which tells
        // the person after they have written one. The old driver protocol had
        // three pre-flight checks for exactly this and the bridge to this
        // screen never carried them over; the contract asks once instead, and
        // the answer carries what to do about it.
        {
            let session = session.clone();
            let host = self.host.clone();
            let keys = wake_tx.clone();
            tokio::spawn(async move {
                let Ok(HostReply::Readiness {
                    ready: false,
                    why,
                    fix,
                }) = readiness.call(HostCommand::Readiness { session }).await
                else {
                    return;
                };
                // Keep the recovery commands available above the composer.
                if let Some(why) = why {
                    host.moment.write().expect("moment poisoned").unready = Some(why);
                    let _ = keys.send(Wake::Fact);
                }
                // Dispatched the way a modal's pick is: the host names one of
                // this screen's own commands, and naming it is as far as its
                // say goes.
                if let Some(fix) = fix {
                    let _ = keys.send(Wake::Chose(Some(fix)));
                }
            });
        }

        // Remote availability is asked once; local replacement is watched thereafter.
        // The hint is only said
        // if there is one. The launcher decides the words (a package manager
        // upgrades some installs, not `/upgrade`); the row draws them.
        if let Some(check) = ctx.service::<UpdateCheckSvc>() {
            let host = self.host.clone();
            let keys = wake_tx.clone();
            tokio::spawn(async move {
                crate::update::watch(
                    check,
                    |notice| {
                        match notice {
                            crate::update::UpdateNotice::Available(hint) => {
                                host.moment.write().expect("moment poisoned").update = Some(hint);
                                let _ = keys.send(Wake::Fact);
                            }
                            crate::update::UpdateNotice::Installed(change) => {
                                {
                                    let mut moment = host.moment.write().expect("moment poisoned");
                                    moment.update = None;
                                    moment.restart_hint = Some(change.hint);
                                }
                                // Also retain the one-time explanation in the conversation.
                                deliver(
                                    &host,
                                    &keys,
                                    crate::command::Outcome::Said(change.message),
                                );
                            }
                        }
                    },
                    keys.closed(),
                )
                .await;
            });
        }

        // How much this session may do without asking, asked once before the
        // events start. The mode can be set before this screen subscribed — a
        // host's own `--dangerously-skip-permissions` seeds it at startup — and
        // an event pushed to nobody is an event nobody heard. So the read
        // happens here and `HostEvent::ModeChanged` carries it from then on,
        // which is the same bargain as the readiness question above and the
        // autonomy line: the one thing that must not happen is a session
        // running unattended while the row says it is an ordinary one.
        {
            let announced = session.clone();
            let control = mode_of_session;
            let host = self.host.clone();
            let keys = wake_tx.clone();
            tokio::spawn(async move {
                let Ok(HostReply::Mode { mode }) =
                    control.call(HostCommand::Mode { session }).await
                else {
                    return;
                };
                // Through the same filter the pushed news takes: what arrived
                // is about the session this screen follows, and `took_mode` is
                // where that is decided.
                if took_mode(&host.moment, &announced, mode) {
                    let _ = keys.send(Wake::Fact);
                }
            });
        }

        if let Some(text) = initial {
            // A start-up prompt is text by construction — there is no composer
            // yet, so there is nothing it could have been attached to. Kept as
            // `last_sent` all the same, so an Escape that stops this first turn
            // hands it back the way it would any other (see `Action::Escape`).
            self.host.moment.write().expect("moment poisoned").last_sent =
                Some(Arc::new(text.clone()));
            let _ = client.send(text, Vec::new());
        }

        // A picture already on the clipboard when the screen comes up is as
        // much news as one that arrives later.
        let mac_clipboard = self.surface.caps().paste_image == crate::caps::PasteImage::Mac;
        self.look_at_clipboard(true);
        let mut terminal_input_error = None;
        let mut quit = false;
        // Whether what is on screen is out of date. `compose` walks the stream
        // and encodes a whole screen, so a frame is composed when the loop is
        // about to go idle on it rather than on the way past: a wake that
        // changed nothing must not cost one. The first is owed — nothing has
        // been drawn yet.
        let mut stale = true;
        // Keys to be taken again before anything else is read: a burst of
        // arrows that turned out not to be a wheel for the composer
        // (`Input::ArrowBurst`) goes back through the ordinary routing, in the
        // order it came and ahead of whatever arrived after it.
        let mut replay: std::collections::VecDeque<Wake> = std::collections::VecDeque::new();
        // Wakes answered since that frame. See [`COALESCE_LIMIT`].
        let mut coalesced = 0usize;
        let mut painted_size = self.surface.size();
        let mut approval_on_screen = None;
        let mut frame = 0;
        let mut composer_on_screen = false;
        let mut last_menu_hover = None;
        // Whether the screen could take a background question at the last frame,
        // so the moment it can is seen once (see [`became_ready`]).
        let mut was_ready = false;
        // When a drag held at the edge is next due a row. Kept across passes so
        // that other wakes — a streaming answer sends them faster than the beat —
        // do not keep pushing it back: a timeout made afresh each pass would
        // never run out while the reply streams.
        let mut edge_due: Option<tokio::time::Instant> = None;
        while !quit {
            // The composer's menu is the one thing here that follows the
            // pointer, so free motion is on exactly while it is up: with it on,
            // the terminal reports every cell the pointer crosses, and with
            // nothing following the pointer that is a packet per cell for
            // nothing. Asked here, at the top of every iteration, rather than
            // at each place the menu opens and closes — there are five of those
            // and one question, and a question asked in one place cannot
            // disagree with the answer. It has to be here rather than at the
            // foot of the loop because the pointer paths `continue` past
            // anything down there.
            //
            // **Three** things follow the pointer now, and any one of them is a
            // reason for the terminal to report every cell it crosses: the
            // composer's menu, a question on screen — where the row under the
            // pointer is the row a click would take — and the slash menu, which
            // lights the row the pointer is over for the same reason.
            //
            // This is a request to the terminal, not a redraw: it changes what
            // the terminal *sends*, not what is on the screen, which is why it
            // is not folded into `stale`.
            self.surface.set_motion(
                self.host.context_menu_open()
                    || self.host.menu_open()
                    || self.host.asks.is_waiting()
                    || self.team_on_screen(),
            );
            // The conversation's first word, asked for here and once.
            //
            // Ahead of the paint below rather than inside it: an opening is the
            // *reason* for a frame, not something to add to one already owed. A
            // new session has no facts, so nothing else would mark the screen
            // stale and the welcome would wait for a frame that never comes.
            //
            // Open once the session's model is known. A late description still
            // places the welcome above already rendered paged history.
            {
                // The welcome waits for the agent's description, which never
                // comes while no turn can be taken (no provider, no agent). The
                // readiness answer stands in for it then, so the page opens as
                // it does anywhere else instead of staying blank.
                let unready = self
                    .host
                    .moment
                    .read()
                    .expect("moment poisoned")
                    .unready
                    .is_some();
                let setup_view = model_setup
                    .as_ref()
                    .filter(|setup| setup.required())
                    .and_then(|setup| {
                        if self.host.providers_open() {
                            Some(crate::model_setup::SetupView::Provider)
                        } else {
                            setup.view(self.surface.size().1)
                        }
                    });
                if let Some(opening) = setup_opening.as_mut() {
                    if opening.model_setup != setup_view {
                        opening.model_setup = setup_view.clone();
                        if setup_view.is_none() {
                            opening.model =
                                client.described().and_then(|description| description.model);
                        }
                        stale |= self.host.refresh_opening(opening);
                    }
                    if setup_view.is_none() {
                        setup_opening = None;
                    }
                }
                if owes_opening {
                    let described = client.described();
                    if described.is_some()
                        || unready
                        || model_setup.as_ref().is_some_and(|setup| setup.required())
                    {
                        let (cwd, providers, season) = {
                            // Stamped here: this can run before the first paint.
                            let mut m = self.host.moment.write().expect("moment poisoned");
                            clock.stamp(&mut m);
                            // Not on a short screen, where the welcome's own
                            // words need the rows.
                            let season = m
                                .season()
                                .filter(|_| self.surface.size().1 >= FESTIVE_MIN_ROWS);
                            (m.cwd.clone(), m.providers.clone(), season)
                        };
                        // The welcome names the model the way the picker and the
                        // status row do: by the gateway's display alias when the
                        // live model has one, the wire name otherwise.
                        let model = described.as_ref().and_then(|d| d.model.clone());
                        let model = model.map(|name| {
                            providers
                                .models()
                                .iter()
                                .find(|m| m.model == name || m.id == name)
                                .and_then(|m| m.localized_alias().map(str::to_string))
                                .unwrap_or(name)
                        });
                        let open =
                            crate::module::Opening {
                                // Folded upstream: reading the environment is this
                                // function's business, and a module may not.
                                cwd: crate::text::collapse_home(&cwd),
                                // From the agent's own description, not from a
                                // service of the agent: this screen is a separate App
                                // (`docs/adr/0022`), and reading into the agent's tree
                                // is what `tests/guards.rs`
                                // (`the_screen_reads_no_service_of_the_agents`)
                                // forbids.
                                model,
                                version: env!("CARGO_PKG_VERSION"),
                                commands: self.host.commands.all(),
                                // Resolved **here**, not when the welcome producer
                                // mounted: the launcher's rows mount after the
                                // screen's, so a lookup at mount time would be empty
                                // for the one launcher that has words to provide.
                                // This runs after the whole tree is up.
                                words: self.ctx.lock().expect("ctx poisoned").as_ref().and_then(
                                    |ctx| ctx.service::<crate::plugin::WelcomeWordsSvc>(),
                                ),
                                note: welcome_note.clone(),
                                model_setup: setup_view.clone(),
                                season,
                            };
                        // Spent only by a welcome that was drawn: a session whose
                        // history stood the welcome down leaves it for the next.
                        let opened = self
                            .host
                            .open_conversation(crate::block::Coord::default(), &open);
                        if opened && season.is_some() {
                            let mut m = self.host.moment.write().expect("moment poisoned");
                            m.welcome_since = Some(m.now);
                        }
                        if opened && setup_view.is_some() {
                            setup_opening = Some(open);
                        }
                        if opened && welcome_note.take().is_some() && launcher_note_pending {
                            // Drawn: only now is it spent on the launcher's side.
                            if let Some(seen) = self
                                .ctx
                                .lock()
                                .expect("ctx poisoned")
                                .as_ref()
                                .and_then(|ctx| ctx.service::<WelcomeNoteSeenSvc>())
                            {
                                seen.seen();
                            }
                        }
                        stale |= opened;
                        // This launch's notices, under the welcome just drawn —
                        // or, where the history stood it down, after what is
                        // there. Once: the list is drained.
                        stale |= say_opening_notices(&mut opening_notices);
                        // Try once per view; SessionChanged raises this again
                        // and replaces the stream, including its opening marker.
                        owes_opening = false;
                    }
                }
                // No welcome in time: said anyway, where they always were.
                if !opening_notices.is_empty()
                    && notices_held_since.elapsed() >= OPENING_NOTICE_WAIT
                {
                    stale |= say_opening_notices(&mut opening_notices);
                }
            }
            if !owes_opening || notices_held_since.elapsed() >= OPENING_NOTICE_WAIT {
                for event in opening_events.drain(..) {
                    stale |= self.on_event(event);
                }
            }
            if stale && !client.replaying() && (coalesced >= COALESCE_LIMIT || wake.is_empty()) {
                // The reading the frame about to be painted is drawn from. Facts
                // absorb against whatever the last one was — a frame at most out
                // of date, and the only reading available between commits.
                {
                    let mut m = self.host.moment.write().expect("moment poisoned");
                    clock.stamp(&mut m);
                    m.settle_festive();
                }
                self.refresh_mcp_request(false);
                self.refresh_members();
                // A question that arrived while the loop was asleep is brought
                // onto the moment here, before the frame it appears in is
                // composed. The question panel renders from the moment, and the
                // queue is the truth about whether one is waiting, so this is
                // where the two are reconciled — in one place, before any frame
                // can be drawn from a disagreement.
                self.host.sync_asking();
                // 提上来的那条答掉了（不论是怎么答的）：同步放下，下一条才提得上来。
                self.host.settle_bg_question();
                // 屏幕能接后台问询的那一刻（没有别的问询、输入框空了 —— 不论是怎么变成
                // 这样的）：前台优先，空位一出现就轮到后台的。判边沿不判电平 —— 每帧都叫，
                // 宿主不认识这条命令时每帧都会重发一次取回。
                let ready = self.host.bg_question_ready();
                if became_ready(was_ready, ready) {
                    self.pour_bg_question();
                }
                was_ready = ready;
                // Resize events may arrive before the terminal reports its new size.
                let size = self.surface.size();
                if size != painted_size {
                    self.host.reanchor_after_resize(painted_size, size);
                    painted_size = size;
                }
                last_menu_hover = None;
                let (approval, composer) = self.paint(painted_size);
                frame += 1;
                approval_on_screen = approval.map(|presentation| ApprovalInput {
                    presentation,
                    frame,
                });
                composer_on_screen = composer;
                *presented_approval.lock().expect("approval poisoned") = approval_on_screen;
                stale = false;
                coalesced = 0;
            }
            // A drag held at the conversation's edge needs a beat of its own:
            // the terminal sends nothing while the pointer is still.
            let now = tokio::time::Instant::now();
            let held = self
                .host
                .moment
                .read()
                .expect("moment poisoned")
                .edge_scroll
                .is_some();
            edge_due = held.then(|| edge_due.unwrap_or(now + EDGE_SCROLL_EVERY));
            let edge = edge_due.map(|due| due.saturating_duration_since(now));
            let mut timer = self.next_look();
            if !opening_notices.is_empty() || !opening_events.is_empty() {
                // Held back for up to `OPENING_NOTICE_WAIT`, which only a wake
                // finds has passed.
                timer = timer.min(crate::module::SPINNER_FRAME);
            }
            if let Some(left) = edge {
                timer = timer.min(left);
            }
            if let Some(until) = self
                .host
                .moment
                .read()
                .expect("moment poisoned")
                .scrollbar_until
            {
                let left = until.saturating_duration_since(now);
                timer = timer.min(left);
            }
            let clipboard_due = {
                let m = self.host.moment.read().expect("moment poisoned");
                if let Some(left) = crate::terminal_image::next_change(m.mascot_started, m.now) {
                    timer = timer.min(left);
                }
                let panel = m
                    .festive_since
                    .and_then(|since| crate::festive::next_frame(m.now.0.saturating_sub(since.0)));
                for left in [m.next_welcome_frame(), panel].into_iter().flatten() {
                    timer = timer.min(left);
                }
                // Terminal.app and iTerm2 can keep focus throughout a screenshot
                // and send nothing on Cmd+V. Check metadata on the existing
                // loop, which wakes both on idle ticks and on streaming output.
                mac_clipboard
                    && composer_on_screen
                    && self.focused.load(Ordering::SeqCst)
                    && m.secret.is_none()
                    && m.clip.due(now.into_std())
                    && !self.surface.showing_transcript()
            };
            if clipboard_due {
                self.look_at_clipboard(false);
            }
            if self.host.mcp_needs_poll() {
                timer = timer.min(std::time::Duration::from_secs(1));
            }
            let woke = match replay.pop_front() {
                Some(again) => again,
                // Due already: the queue kept the loop busy past the beat.
                None if edge.is_some_and(|left| left.is_zero()) => Wake::EdgeScroll,
                None => match tokio::time::timeout(timer, wake.recv()).await {
                    Ok(Some(w)) => w,
                    Ok(None) => Wake::Closed,
                    Err(_) if edge == Some(timer) => Wake::EdgeScroll,
                    Err(_) => Wake::Tick,
                },
            };
            // What woke the loop happened now, and the last frame may be a whole
            // `IDLE_LOOK` old: a notice said at that frame's reading would leave
            // that much too soon.
            clock.stamp(&mut self.host.moment.write().expect("moment poisoned"));
            let (woke, input_approval, input_receipt) = match woke {
                Wake::InputOverApproval(input, receipt) => {
                    let approval =
                        approval_on_screen.and_then(|current| receipt.for_input(&input, current));
                    (Wake::Input(input), approval, Some(receipt))
                }
                other => (other, None, None),
            };
            if matches!(woke, Wake::Input(Input::Resize(..) | Input::Focus(_))) {
                ask_tmux.notify_one();
            }
            if matches!(woke, Wake::EdgeScroll) {
                edge_due = None;
            }
            coalesced += 1;
            // `/raw` has the conversation on the terminal's own screen. A key
            // is the way back, whichever key; a paste or anything the pointer
            // does belongs to that screen, not to this one. Everything else
            // (the turn streaming on, a resize) goes on as usual — the frames
            // it asks for are not drawn until the screen is back.
            if self.surface.showing_transcript() {
                approval_on_screen = None;
                *presented_approval.lock().expect("approval poisoned") = None;
                match &woke {
                    Wake::Input(Input::Key(_)) => {
                        self.surface.back_from_transcript();
                        stale = true;
                        continue;
                    }
                    Wake::Input(
                        Input::Paste(_)
                        | Input::Mouse(..)
                        | Input::ArrowBurst { .. }
                        | Input::Focus(_),
                    ) => continue,
                    _ => {}
                }
            }
            if let Wake::Input(input) = &woke {
                if matches!(
                    input,
                    Input::Resize(..) | Input::Key(_) | Input::Focus(false)
                ) {
                    *self.scroll_drag.lock().expect("scroll drag poisoned") = None;
                }
                stale |= self.surface.observe_input_with_repaint(input);
            }
            // The pointer's own vocabulary, needed in the patterns below rather
            // than only inside an arm body.
            use crate::surface::Click;
            // Say the mouse mode again on the wakes that can follow a terminal
            // putting its own tracker back without telling us — every tick, and
            // every keystroke. Idempotent by construction (a DECSET for a mode
            // already set changes nothing), so the cost is bytes and no state.
            //
            // Deliberately *not* on mouse events, which is the tempting case to
            // include and the one that would cost the most: an arriving mouse
            // event is itself proof that the tracker is on, so repeating the
            // mode there buys nothing. While the menu is up it is worse than
            // nothing — free motion reports every cell the pointer crosses, so
            // healing on each of those is exactly the packet-per-cell price
            // `ansi::MOUSE_MOTION_ON` exists to avoid, paid for information the
            // event already carries. The one mouse event worth acting on is the
            // one that should not have arrived at all; see the `Hover` arm below.
            //
            // Here rather than at the top of the loop because `woke` is what
            // says which of these it was, and before the `match` because the
            // pointer arms `continue` past anything below.
            if matches!(&woke, Wake::Tick | Wake::Input(Input::Key(_))) {
                self.surface.heal_mouse();
            }
            // A focus change bypasses the usual interval on all platforms.
            match &woke {
                Wake::Input(Input::Focus(true)) => self.look_at_clipboard(true),
                Wake::Input(Input::Key(_)) => self.look_at_clipboard(false),
                _ => {}
            }
            let closed = matches!(woke, Wake::Closed | Wake::TerminalInputFailed(_));
            match woke {
                Wake::InputOverApproval(..) => unreachable!("input was normalized"),
                Wake::Closed => quit = true,
                Wake::TerminalInputFailed(error) => {
                    terminal_input_error = Some(error);
                    quit = true;
                }
                // The fact was folded into the stream by the listener that sent
                // this, so what is drawn is a frame behind it now.
                //
                // A command's answer arrives this way, after the command ran —
                // so a `/model` that moved the selection id is marked here,
                // whichever order its reply and its description came in.
                Wake::SessionReferences => {
                    // Escape stays closed; asynchronous arrivals do not replace
                    // the row the person is about to choose.
                    if self.host.menu_open() {
                        let selected = self.host.menu_selected();
                        self.refresh_menu();
                        if let Some(value) = selected {
                            self.host.menu_select_value(&value);
                        }
                        stale = true;
                    }
                }
                Wake::History {
                    session,
                    request,
                    initial,
                    cursor,
                    result,
                } => {
                    stale |= self.accept_history(&session, request, initial, cursor, result);
                }
                Wake::ResumeList {
                    request,
                    session,
                    result,
                } => {
                    if session == self.client.session()
                        && self.host.finish_resume_list(request, result)
                    {
                        self.fetch_resume_preview();
                        stale = true;
                    }
                }
                Wake::Fact => {
                    stale = true;
                    if client.take_remark() {
                        self.refresh_providers();
                    }
                }
                Wake::ProviderModelsEnriched {
                    original,
                    drafts,
                    before,
                    after,
                    session,
                    generation,
                    claim,
                } => {
                    self.models_enriched(
                        original, drafts, before, after, session, generation, claim,
                    );
                    stale = true;
                }
                Wake::ProviderSwitched {
                    claim,
                    account,
                    id,
                    result,
                } => {
                    self.provider_switched(&claim, &account, &id, result);
                    stale = true;
                }
                // Most of what arrives here moves nothing on the screen: a
                // streamed delta is already in the transcript by the time it is
                // projected into this event, and this is the same news again.
                // `on_event` says which arrivals did move it.
                // Runtime startup warnings use the event channel, rather than
                // OpeningNoticesSvc. Give both paths the same welcome ordering.
                // Terminal errors still take effect immediately.
                Wake::Event(
                    event @ AgentEvent::Error {
                        ends_turn: false, ..
                    },
                ) if owes_opening && notices_held_since.elapsed() < OPENING_NOTICE_WAIT => {
                    opening_events.push(event);
                }
                Wake::Event(event) => stale |= self.on_event(event),
                // The host put another session in place of this one: draw that
                // one, from its first fact, in a stream of its own.
                Wake::Host(HostEvent::SessionChanged { session, .. }) => {
                    *self.scroll_drag.lock().expect("scroll drag poisoned") = None;
                    if session != client.root() {
                        self.background_switching.store(0, Ordering::SeqCst);
                        let team_return = self
                            .pending_background_switch
                            .lock()
                            .expect("background switch poisoned")
                            .take()
                            .filter(|pending| pending.target == session);
                        // What a recap would be about is the conversation that
                        // just left the screen.
                        self.drop_recap();
                        *self.turn_began.lock().expect("turn poisoned") = None;
                        self.away_this_turn.store(false, Ordering::SeqCst);
                        self.last_reply.lock().expect("reply poisoned").clear();
                        self.members.clear();
                        self.host.switch_session();
                        // `/cd` is a new session somewhere else: the status row,
                        // the welcome and the shell rows follow it there — asked
                        // before its facts come, see `session_dir_of`.
                        if let Some(dir) = session_dir_of(&client, &session).await {
                            self.host.set_session_dir(&dir);
                        }
                        client.follow_switched(&session);
                        {
                            let mut m = self.host.moment.write().expect("moment poisoned");
                            m.lead = session.clone();
                            m.viewing = session.clone();
                            m.team_return = team_return.map(|pending| crate::moment::TeamReturn {
                                session: pending.return_to,
                                current_label: pending.label,
                            });
                        }
                        // This runtime may have changed mode while it was in the
                        // background, when its host events were not forwarded.
                        if let Some(control) = client.control() {
                            if let Ok(HostReply::Mode { mode }) = control
                                .call(HostCommand::Mode {
                                    session: session.clone(),
                                })
                                .await
                            {
                                took_mode(&self.host.moment, &session, mode);
                            }
                        }
                        // The session that arrives owes its own first word.
                        // `switch_session` empties the stream (`host.rs`
                        // `switch_view`), so the question below is live again —
                        // and it is asked, not answered, once per session. Left
                        // down, a session started with `/clear` opened bare: the
                        // welcome block is produced by `open_conversation` alone,
                        // and nothing else asks.
                        owes_opening = true;
                        setup_opening = None;
                        self.host.say(
                            t(Msg::SwitchedToSession { session: &session }).into_owned(),
                            false,
                        );
                    }
                    stale = true;
                }
                // Keep clock/counter updates in the badge. Meaningful goal
                // stage transitions get one neutral explanation so a later
                // continuation failure cannot look like a failed prior reply.
                Wake::Host(HostEvent::Autonomy { session, running }) => {
                    stale |= took_goal_progress(&self.host, &session, running);
                }
                // How much the session may do without asking. Kept, not said:
                // the mode is drawn on the status row, and a line of prose per
                // change would put a sentence in the conversation for a badge
                // that already says it — a person's own Shift+Tab would read as
                // news.
                Wake::Host(HostEvent::ModelSelectionPending {
                    session,
                    current_model,
                }) => {
                    let visible = {
                        let moment = self.host.moment.read().expect("moment poisoned");
                        moment.viewing == session || moment.lead == session
                    };
                    if visible {
                        self.host.say(
                            t(Msg::ModelNextTurn {
                                model: &current_model,
                            })
                            .into_owned(),
                            false,
                        );
                        stale = true;
                    }
                }
                Wake::Host(HostEvent::ReasoningEffortPending {
                    session,
                    previous,
                    effort,
                    next_turn,
                }) => {
                    let visible = {
                        let moment = self.host.moment.read().expect("moment poisoned");
                        moment.viewing == session || moment.lead == session
                    };
                    if visible {
                        let default = t(Msg::StatusEffortDefault);
                        let label = |level: Option<atomcode_kernel::provider::ReasoningEffort>| {
                            level
                                .map(|level| level.as_str())
                                .unwrap_or(default.as_ref())
                        };
                        self.host.say(
                            t(Msg::EffortPending {
                                previous: label(previous),
                                effort: label(effort),
                                next_turn,
                            })
                            .into_owned(),
                            false,
                        );
                        stale = true;
                    }
                }
                Wake::Host(HostEvent::ModeChanged { session, mode }) => {
                    stale |= took_mode(&self.host.moment, &session, Some(mode));
                }
                // What waits to run after the turn (issue #1909). The lead's
                // queue: members have none of their own.
                Wake::Host(HostEvent::QueueChanged {
                    session,
                    items,
                    removed,
                }) => {
                    let lead = {
                        let m = self.host.moment.read().expect("moment poisoned");
                        m.lead == session || m.viewing == session
                    };
                    if lead {
                        self.host.set_runtime_queue(items, removed);
                        stale = true;
                    }
                }
                // A guess at what might be said next. Kept, not said: nobody
                // said it, so it is not a line of the conversation — it sits
                // under the field until it is taken or stops applying.
                Wake::Host(HostEvent::Suggested { session, text }) => {
                    stale |= took_suggestion(&self.host.moment, &session, &text);
                }
                // A goal ended: said once, in the conversation, as what it is —
                // good news when met, a caution when it stopped undecided.
                Wake::Host(HostEvent::GoalEnded {
                    session,
                    condition,
                    met,
                    summary,
                }) => {
                    stale |= took_goal_end(&self.host, &session, condition, met, summary);
                }
                // The turn finished; the log did not get it. Said loudly and
                // at once: the log is the session's only authority
                // (`docs/adr/0024`), so a person who is not told now will find
                // out by resuming tomorrow into a conversation missing a turn.
                // The sessions out of view changed. Kept, not said: the panel
                // draws them, and a line per state change would bury the
                // conversation on screen under news about the ones that are not.
                Wake::Host(HostEvent::BackgroundChanged { sessions }) => {
                    // 没有"它做完了"这一行:干完的**内容**由宿主投回发起它的那段对话
                    // (`background.rs` 的 `deliver_home`),那才是这一屏该出现的消息。
                    // 这里再报一次"做完了、去 /bg 读",同一件事说两遍,而第二遍还把看
                    // 结果这件事留给人自己去开面板。
                    //
                    // 没干完的例外:它什么都不投回来,不说这一句,发起它的人就一直
                    // 在等一个不会来的结果。
                    let view = crate::bg::BgView::from_host(sessions);
                    let before = self.host.moment.read().expect("moment poisoned").bg.clone();
                    for (slot, title) in view.newly_failed(&before) {
                        self.say(&t(Msg::BgFailedTip {
                            slot,
                            title: &title,
                        }));
                        stale = true;
                    }
                    stale |= self.host.show_bg(view);
                    // 提上来的那条还站得住吗 —— 列表变了就是问它的时机。
                    stale |= self.host.drop_stale_bg_question();
                    self.pour_bg_question();
                }
                Wake::Host(HostEvent::PersistenceFailed { message, .. }) => {
                    self.host.say(
                        t(Msg::TurnNotStored { message: &message }).into_owned(),
                        true,
                    );
                    stale = true;
                }
                Wake::Host(_) => {}
                Wake::Act(action) => {
                    quit = self.act(action, &client);
                    stale = true;
                }
                Wake::Remote(line) => {
                    self.run_remotely(&line);
                    stale = true;
                }
                Wake::Foreground {
                    request,
                    session,
                    target,
                } => {
                    let control = client.control();
                    if let Some(keys) = self.wake.lock().expect("wake poisoned").clone() {
                        tokio::spawn(async move {
                            let result = match control {
                                Some(control) => {
                                    control
                                        .call(atomcode_host_api::HostCommand::Foreground {
                                            session,
                                            target: target.clone(),
                                        })
                                        .await
                                }
                                None => Err(atomcode_host_api::HostError::Unavailable),
                            };
                            let error = match result {
                                Ok(atomcode_host_api::HostReply::SessionChanged { .. }) => None,
                                Ok(reply) => Some(atomcode_host_api::HostError::Failed {
                                    message: format!("{reply:?}"),
                                }),
                                Err(error) => Some(error),
                            };
                            if let Some(error) = error {
                                let _ = keys.send(Wake::ForegroundFailed {
                                    request,
                                    target,
                                    error,
                                });
                            }
                        });
                    }
                }
                Wake::ForegroundFailed {
                    request,
                    target,
                    error,
                } => {
                    if self.finish_background_switch(request, &target) {
                        self.host.say(crate::commands::refusal(error), true);
                        stale = true;
                    }
                }
                Wake::Chose(chosen) => {
                    self.chose(chosen);
                    stale = true;
                }
                Wake::PullBgQuestion => self.pour_bg_question(),
                Wake::TmuxMouse => {
                    if self.surface.recheck_mouse() {
                        let why = if self.surface.mouse() {
                            Msg::MouseTaken
                        } else {
                            self.end_drags();
                            Msg::MouseDisabledByTmux
                        };
                        self.host
                            .say_for(t(why).into_owned(), false, MOUSE_NOTICE_MS);
                        stale = true;
                    }
                }
                Wake::Tick => {
                    {
                        let mut m = self.host.moment.write().expect("moment poisoned");
                        if m.scrollbar_until
                            .is_some_and(|t| t <= tokio::time::Instant::now())
                        {
                            m.scrollbar_until = None;
                        }
                        m.tick = m.tick.wrapping_add(1);
                    }
                    self.idle_beat();
                    stale = true;
                }
                // A drag held still at the conversation's edge: one more row.
                Wake::EdgeScroll => {
                    let mut m = self.host.moment.write().expect("moment poisoned");
                    if let Some((x, y)) = m.edge_scroll {
                        if m.stream_selection.is_some() {
                            self.drag_in_conversation(&mut m, x, y, true);
                        } else {
                            m.edge_scroll = None;
                        }
                    }
                    stale = true;
                }
                // Reports already in flight may outlive a handoff. They cannot
                // open our menu or read a clipboard while the terminal owns
                // selection and paste (notably PuTTY over SSH).
                Wake::Input(Input::Mouse(..)) if !self.surface.mouse() => {}
                // A late motion packet can outlive the menu that requested it.
                // Reassert the intended mode, but motion alone does not prove
                // that the terminal reclaimed the mouse. Do not announce that.
                Wake::Input(Input::Mouse(Click::Hover, ..))
                    if !self.surface.motion()
                        && !self.surface.reports_every_move()
                        && !self.host.context_menu_open()
                        && !self.host.menu_open()
                        && !self.host.asks.is_waiting()
                        && !self.team_on_screen() =>
                {
                    self.surface.heal_mouse();
                }
                // Acted on above; a change of focus draws nothing by itself.
                // Looking away during a turn is one of the reasons it gets a
                // recap when it ends.
                Wake::Input(Input::Focus(gained)) => {
                    self.focused.store(gained, Ordering::SeqCst);
                    if !gained && self.host.moment.read().expect("moment poisoned").turn_open {
                        self.away_this_turn.store(true, Ordering::SeqCst);
                    }
                }
                // The wheel, as the terminal's arrow keys (see `pump_input`).
                // Where those arrows would have reached the composer — and
                // recalled old prompts into it, one per notch — they scroll the
                // conversation, which is what the wheel was turned for. Anywhere
                // else (a panel, a menu, a question: things whose list the
                // arrows walk) they are the keys they were, taken again in order.
                Wake::Input(Input::ArrowBurst { up, n }) => {
                    // A lone ↓ the composer and the conversation have no use
                    // for steps into the team panel, as a pressed one does.
                    let browser = crate::browser_terminal::detected();
                    let alternate_scroll = crate::ansi::alternate_scroll_enabled();
                    if !up
                        && n == 1
                        && !browser
                        && !alternate_scroll
                        && self.down_reaches_team()
                        && self.host.focus_team()
                    {
                        stale = true;
                        continue;
                    }
                    // The wheel over a team panel that has the keyboard walks
                    // its rows and stays in it: replayed as keys, ↑ off the
                    // first row would leave, and the rest of the notch would
                    // recall old prompts into the composer. A lone arrow is a
                    // key pressed, and is taken as one.
                    if n > 1 && self.host.team_focused() {
                        let rows = n.min(i32::MAX as usize) as i32;
                        self.host.move_team_by(if up { -rows } else { rows });
                        stale = true;
                        continue;
                    }
                    if arrows_scroll(
                        self.surface.mouse(),
                        crate::caps::wheel_may_send_arrows(),
                        alternate_scroll || browser,
                        self.arrows_reach_the_composer()
                            && (browser || !(n == 1 && self.caret_moves_within_draft(up))),
                    ) {
                        let step = if alternate_scroll {
                            CONVERSATION_WHEEL_LINES
                        } else {
                            1
                        };
                        let lines = (n.min(i32::MAX as usize) as i32).saturating_mul(step);
                        quit = self.act(Action::Scroll(if up { -lines } else { lines }), &client);
                    } else {
                        let key = crate::surface::KeyPress::plain(if up {
                            crate::surface::Key::Up
                        } else {
                            crate::surface::Key::Down
                        });
                        // With the receipt the burst arrived under: an approval
                        // takes no key it cannot tie to the frame it was drawn in.
                        replay.extend((0..n).map(|_| input_wake(Input::Key(key), input_receipt)));
                    }
                    stale = true;
                }
                Wake::Input(Input::Resize(..)) => {
                    // A resize is the terminal reflowing its own screen under
                    // us, and the repaint diff skips a row whose bytes did not
                    // change — so a screen the terminal rewrapped would stay
                    // rewrapped wherever our own content did not move. This is
                    // the one moment we *know* the cache is describing a screen
                    // that no longer exists; the size comparison in
                    // `Rows::patch_from` only catches the case where the size
                    // the terminal reports has already changed, and the event
                    // can arrive before it has. `ctrl-l` is the other way to
                    // say the same thing.
                    self.surface.forget();
                    stale = true;
                }
                // The wheel scrolls the conversation, not the terminal's own
                // history — in the alternate screen that history is the shell's,
                // so a wheel the terminal keeps would scroll the wrong thing.
                Wake::Input(Input::Mouse(click, x, y)) => {
                    // A shift-press is a press in everything but what it does
                    // to a held selection, which is decided where a press
                    // becomes a selection gesture (below).
                    let shift = matches!(click, crate::surface::Click::ShiftPress);
                    let click = if shift {
                        crate::surface::Click::Press
                    } else {
                        click
                    };
                    use crate::surface::Click;
                    // The middle button pastes into the composer, wherever it is
                    // pressed — a terminal's own gesture, which taking the mouse
                    // took from it. A menu that is up is put away first: the
                    // press was not for it.
                    if matches!(click, Click::MiddlePress) {
                        self.host.close_context_menu();
                        quit = self.paste_clipboard_text(&client);
                        stale = true;
                        continue;
                    }
                    // The slash menu, before anything else looks at the pointer.
                    // A list with a lit row is something a press can choose from
                    // and a pointer can travel over, and both of those are the
                    // menu's while it is up. A press that lands *off* it is not
                    // swallowed: it falls through, and the composer recomputes
                    // the menu from whatever the press did.
                    if matches!(click, Click::Press) {
                        if let Some(name) = self.host.menu_click(x, y) {
                            quit = self.take_command(&name, &client);
                            stale = true;
                            continue;
                        }
                    }
                    if matches!(click, Click::Hover) && self.host.menu_open() {
                        stale |= self.host.menu_hover(x, y);
                    }
                    // The composer's menu, before anything else looks at the
                    // pointer. A menu that is up takes the press: choosing from
                    // it is what a press means while it is there. A press
                    // anywhere else puts it away *and* still means what it
                    // meant, which is why "dismissed" falls through rather than
                    // swallowing the event.
                    if let Some(handled) = self.pointer_in_menu(click, x, y, &client) {
                        quit = handled;
                        stale = true;
                        continue;
                    }
                    // A press is not yet a click and not yet a selection —
                    // which it becomes is decided at the release, by whether
                    // the pointer moved. Deciding at the press would mean
                    // folding a block every time someone selects text on it.
                    // The wheel over the settings panel is the panel's: its
                    // read-only pages can be longer than it is, and a wheel
                    // that scrolled the conversation *behind* an open panel
                    // would be a wheel that does nothing a person can see.
                    if matches!(click, Click::WheelUp | Click::WheelDown) {
                        let by = match click {
                            Click::WheelUp => -WHEEL_LINES,
                            _ => WHEEL_LINES,
                        };
                        if let Some(flow) = self.host.overlays.current() {
                            flow.scroll(by);
                            stale = true;
                            continue;
                        }
                        if self.host.todo_wheel(x, y, by) {
                            stale = true;
                            continue;
                        }
                        if self.host.settings_wheel(x, y, by) {
                            stale = true;
                            continue;
                        }
                        // And over the providers panel, which is a list longer
                        // than the rows it is given.
                        if self.host.plugins_wheel(x, y, by) {
                            stale = true;
                            continue;
                        }
                        if self.host.tools_wheel(x, y, by) {
                            stale = true;
                            continue;
                        }
                        if self.host.rewind_wheel(x, y, by) {
                            stale = true;
                            continue;
                        }
                        if self.host.resume_wheel(x, y, by) {
                            self.fetch_resume_preview();
                            stale = true;
                            continue;
                        }
                        if self.host.sheet_wheel(x, y, by) {
                            stale = true;
                            continue;
                        }
                        if self.host.bg_wheel(x, y, by) {
                            stale = true;
                            continue;
                        }
                        if self.host.providers_wheel(x, y, by) {
                            stale = true;
                            continue;
                        }
                    }
                    if self.scrollbar_input(click, x, y) {
                        stale = true;
                        continue;
                    }
                    let action = match click {
                        Click::WheelUp => Some(Action::Scroll(-CONVERSATION_WHEEL_LINES)),
                        Click::WheelDown => Some(Action::Scroll(CONVERSATION_WHEEL_LINES)),
                        Click::Press => {
                            self.presses.fetch_add(1, Ordering::SeqCst);
                            *self.pressed_at.lock().expect("press poisoned") = Some((x, y));
                            // How many presses have landed on this cell in a
                            // row: a second within the window is a word, a third
                            // a line. Recorded on every press so the run is
                            // right even when a press is consumed as chrome below.
                            let clicks = {
                                let now = std::time::Instant::now();
                                let mut streak = self.click_streak.lock().expect("streak poisoned");
                                let n = match *streak {
                                    Some((at, cell, n))
                                        if cell == (x, y)
                                            && now.duration_since(at) <= MULTI_CLICK =>
                                    {
                                        // Saturating: a stuck/auto-repeating button
                                        // must not overflow (panic in debug) — and
                                        // we only distinguish 1 / 2 / ≥3 anyway.
                                        n.saturating_add(1)
                                    }
                                    _ => 1,
                                };
                                *streak = Some((now, (x, y), n));
                                n
                            };
                            // A press on an answer is the answer. It is not the
                            // start of a text selection and not a fold: the
                            // panel is a choice, and waiting for the release
                            // would let a press-and-drag over one answer land on
                            // another one's row.
                            if self.host.asks.is_waiting() {
                                if let Some(row) = self.host.answer_row_at(x, y) {
                                    if let Some((id, step)) = self
                                        .host
                                        .click_ask(row, input_approval.map(|approval| approval.id))
                                    {
                                        self.deliver_answer(id, step);
                                    }
                                    stale = true;
                                    continue;
                                }
                            }
                            // A press on the team panel folded to one line opens
                            // it, the way `↓` does — the line names the key, and
                            // a pointer that cannot reach the rows behind it
                            // would be a panel only the keyboard can open.
                            if self.host.team_folded_at(x, y) {
                                self.host.focus_team();
                                stale = true;
                                continue;
                            }
                            if self.host.toggle_todo_at(x, y) {
                                stale = true;
                                continue;
                            }
                            // A press on a team row is a switch to that agent.
                            // The row is what the press took — not "whatever
                            // was focused" — so the pointer's own row is read
                            // here, and the keyboard is handed back either way:
                            // the press has been answered.
                            if let Some(row) = self.host.team_row_at(x, y) {
                                let _ = self.host.point_team_at(row);
                                if let Some(session) = self.host.team_target() {
                                    self.take_team_target(&session);
                                }
                                self.host.unfocus_team();
                                stale = true;
                                continue;
                            }
                            // A press on a page tab shows that page. Tried
                            // before the settings rows, because the tabs are on
                            // the header row and a hit test that ran the other
                            // way round would let a stray row answer first.
                            //
                            // Deliberately **not** falling through to the
                            // selection when it misses: a press on the header is
                            // a press on the panel's chrome, and starting a text
                            // selection on a tab row would copy the panel's own
                            // labels.
                            if self.host.settings_open() {
                                if let Some(tab) = self.host.settings_tab_at(x, y) {
                                    let was_on = self
                                        .host
                                        .moment
                                        .read()
                                        .expect("moment poisoned")
                                        .settings_panel
                                        .as_ref()
                                        .map(|panel| panel.tab);
                                    let _ = self.host.show_settings_tab(tab);
                                    // A click on the Usage tab is a person
                                    // asking for the page, the same as the
                                    // key: the figures on it come from a host
                                    // this screen has not asked since the page
                                    // was last left.
                                    self.entered_usage_tab(was_on);
                                    stale = true;
                                    continue;
                                }
                                // And on the inner row, when the page has one.
                                // Tried here for the same reason the outer row
                                // is: it is chrome on a row of its own, and a
                                // hit test that ran the settings rows first
                                // would hand it to whatever the list put there.
                                if let Some(page) = self.host.settings_stats_page_at(x, y) {
                                    let _ = self.host.show_stats_page(page);
                                    stale = true;
                                    continue;
                                }
                            }
                            // The plugins panel's header and rows, on the same
                            // terms: chrome first, so a stray row cannot answer a
                            // press aimed at a tab.
                            if self.host.plugins_open() {
                                if let Some(tab) = self.host.plugins_tab_at(x, y) {
                                    let _ = self.host.show_plugins_tab(tab);
                                    stale = true;
                                    continue;
                                }
                                if let Some(row) = self.host.plugins_row_at(x, y) {
                                    let _ = self.host.point_plugins_at(row);
                                    self.run_plugins_key(crate::surface::KeyPress::plain(
                                        crate::surface::Key::Enter,
                                    ));
                                    stale = true;
                                    continue;
                                }
                            }
                            // And the tools panel: a click on a row points at
                            // it and throws its switch, which is the whole of
                            // what this panel does.
                            if self.host.tools_open() {
                                if let Some(row) = self.host.tools_row_at(x, y) {
                                    let _ = self.host.point_tools_at(row);
                                    self.run_tools_key(crate::surface::KeyPress::plain(
                                        crate::surface::Key::Enter,
                                    ));
                                    stale = true;
                                    continue;
                                }
                            }
                            // And the MCP panel: a click points at the row, and
                            // only a second click on the **same level and row**
                            // presses Enter — the same discipline the keyboard
                            // has, since the actions down here include 停用 and
                            // 登出. The level matters as much as the row: going
                            // in and out of a server puts different things under
                            // the same cell, so comparing rows alone would let
                            // the second half of a double click land on an
                            // action that was not on screen for the first half.
                            if self.host.mcp_open() {
                                if self.host.mcp_switch_at(x, y) {
                                    self.run_mcp_key(crate::surface::KeyPress {
                                        key: crate::surface::Key::Char('s'),
                                        mods: crate::surface::Mods::CTRL,
                                    });
                                    stale = true;
                                    continue;
                                }
                                if let Some(row) = self.host.mcp_row_at(x, y) {
                                    if self.host.mcp_click(row) {
                                        self.run_mcp_key(crate::surface::KeyPress::plain(
                                            crate::surface::Key::Enter,
                                        ));
                                    }
                                    stale = true;
                                    continue;
                                }
                            }
                            // And the rewind panel: a click on a turn points at
                            // it and walks on to the second step — the same two
                            // presses the keyboard makes, so a click can never
                            // reach further than a key can.
                            if self.host.rewind_open() {
                                if let Some(row) = self.host.rewind_row_at(x, y) {
                                    let _ = self.host.point_rewind_at(row);
                                    self.run_rewind_key(crate::surface::KeyPress::plain(
                                        crate::surface::Key::Enter,
                                    ));
                                    stale = true;
                                    continue;
                                }
                            }
                            // And the background panel: a click selects a row, a
                            // second click on the selected row opens it — so a
                            // stray click never switches the conversation.
                            if self.host.bg_open() {
                                if let Some(row) = self.host.bg_row_at(x, y) {
                                    if let Some(step) = self.host.bg_click(row) {
                                        self.run_bg_step(step);
                                    }
                                    stale = true;
                                    continue;
                                }
                            }
                            // And the resume panel: a click on a session points
                            // at it and resumes it, the same as Enter on the row.
                            if self.host.resume_open() {
                                if let Some(row) = self.host.resume_row_at(x, y) {
                                    let _ = self.host.point_resume_at(row);
                                    self.run_resume_key(crate::surface::KeyPress::plain(
                                        crate::surface::Key::Enter,
                                    ));
                                    stale = true;
                                    continue;
                                }
                            }
                            // And the bottom sheet's list: a click is Enter on
                            // the row, the same as the resume panel.
                            if self.host.sheet_open() {
                                // A document's page tabs, chrome first — the
                                // same order the other panels' headers keep.
                                if let Some(tab) = self.host.sheet_tab_at(x, y) {
                                    let _ = self.host.show_sheet_tab(tab);
                                    stale = true;
                                    continue;
                                }
                                if let Some(row) = self.host.sheet_row_at(x, y) {
                                    let _ = self.host.point_sheet_at(row);
                                    self.run_sheet_key(crate::surface::KeyPress::plain(
                                        crate::surface::Key::Enter,
                                    ));
                                    stale = true;
                                    continue;
                                }
                            }
                            // The providers panel's header, on the same terms
                            // as the settings one: chrome first, so a stray row
                            // cannot answer a press aimed at a tab.
                            if self.host.providers_open() {
                                if let Some(key) = self.host.providers_action_at(x, y) {
                                    if key == crate::surface::KeyPress::ctrl('e') {
                                        if let Some(row) = self.host.providers_row_at(x, y) {
                                            self.host.point_providers_at(row);
                                        }
                                    }
                                    self.run_providers_key(key);
                                    stale = true;
                                    continue;
                                }
                                // A press on a row selects it; a press on the
                                // row already selected is its Enter — the same
                                // path as the keyboard's, so a click and a key
                                // cannot come to mean different things.
                                if let Some(row) = self.host.providers_row_at(x, y) {
                                    if self.host.providers_cursor() == Some(row) {
                                        self.run_providers_key(crate::surface::KeyPress::plain(
                                            crate::surface::Key::Enter,
                                        ));
                                    } else {
                                        let _ = self.host.point_providers_at(row);
                                    }
                                    stale = true;
                                    continue;
                                }
                            }
                            // A press on a settings row arms it and takes it,
                            // which is the rule the question and team panels
                            // keep: the row a press lands on is the row that
                            // acts, never a hidden default. It goes through the
                            // return key's own path rather than a second
                            // "confirm the pointed row", so a click and a
                            // keypress cannot come to mean different things.
                            if self.host.settings_open() {
                                if let Some(row) = self.host.settings_row_at(x, y) {
                                    let _ = self.host.point_settings_at(row);
                                    // The key's own path, so a click and a
                                    // keypress cannot come to mean different
                                    // things. Either way a frame is owed: the
                                    // press moved the highlight even when the
                                    // setting did not move.
                                    self.run_settings_key(crate::surface::KeyPress::plain(
                                        crate::surface::Key::Enter,
                                    ));
                                    stale = true;
                                    continue;
                                }
                            }
                            // Reserve these controls for a click on release.
                            if self.host.prompt_header_at(x, y).is_some()
                                || self.host.reasoning_toggle_at(x, y)
                                || self.host.jump_at(x, y)
                            {
                                *self.extend_on_release.lock().expect("extend poisoned") = None;
                                self.act(Action::ClearSelection, &client);
                                stale = true;
                                continue;
                            }
                            // Repeated mascot clicks are still clicks, never
                            // word/line selection over the reserved image cells.
                            let graphics = self
                                .host
                                .moment
                                .read()
                                .expect("moment poisoned")
                                .caps
                                .graphics;
                            let clicks = if clicks >= 2
                                && crate::terminal_image::mascot_at(
                                    &self.host.compose(self.surface.size()),
                                    graphics,
                                    x,
                                    y,
                                ) {
                                1
                            } else {
                                clicks
                            };
                            match clicks {
                                // Forget the press so the release does not become
                                // a `ClickAt` — which, not being a selection
                                // gesture, would clear the word/line we just put
                                // up. The gesture already copied on this press;
                                // the highlight stays, like a drag's does.
                                2 => {
                                    *self.pressed_at.lock().expect("press poisoned") = None;
                                    Some(Action::SelectWord(x, y))
                                }
                                n if n >= 3 => {
                                    *self.pressed_at.lock().expect("press poisoned") = None;
                                    Some(Action::SelectLine(x, y))
                                }
                                // Shift says "carry it on" outright, so it is
                                // done at once and a drag goes on stretching
                                // it. The press is forgotten for the same
                                // reason as above: its release copies the
                                // longer selection instead of becoming a click.
                                _ if shift && self.click_extends(shift, x, y) => {
                                    *self.pressed_at.lock().expect("press poisoned") = None;
                                    Some(Action::ExtendSelection(x, y))
                                }
                                // A plain press cannot say yet: a click carries
                                // the held selection on, a drag starts a new
                                // one. So it starts the new one and sets the
                                // held one aside for the release to decide.
                                _ => {
                                    let held = if self.click_extends(shift, x, y) {
                                        self.host
                                            .moment
                                            .read()
                                            .expect("moment poisoned")
                                            .stream_selection
                                    } else {
                                        None
                                    };
                                    *self.extend_on_release.lock().expect("extend poisoned") = held;
                                    Some(Action::SelectFrom(x, y))
                                }
                            }
                        }
                        // Turned into a `Press` (with `shift` kept) where the
                        // pointer arrives, so none reaches here.
                        Click::ShiftPress => None,
                        Click::Drag => Some(Action::SelectTo(x, y)),
                        Click::Release => {
                            let from = self.pressed_at.lock().expect("press poisoned").take();
                            let set_aside = self
                                .extend_on_release
                                .lock()
                                .expect("extend poisoned")
                                .take();
                            match from {
                                // A click, with a selection set aside for it:
                                // carried on to here, then copied whole.
                                Some(p) if p == (x, y) && set_aside.is_some() => {
                                    let mut m = self.host.moment.write().expect("moment poisoned");
                                    // Once: the next plain click puts it away.
                                    m.stream_selection = set_aside.map(|mut sel| {
                                        sel.extended = true;
                                        sel
                                    });
                                    self.drag_in_conversation(&mut m, x, y, false);
                                    Some(Action::CopySelection)
                                }
                                Some(p) if p == (x, y) => Some(Action::ClickAt(x, y)),
                                Some(_) => Some(Action::CopySelection),
                                // No press to release against: a multi-click
                                // cleared it. Copy whatever is selected (a word,
                                // a line, or a double-click-then-drag extension)
                                // — a no-op when nothing is. The highlight stays.
                                None => Some(Action::CopySelection),
                            }
                        }
                        // A move is not a press: it is the one pointer event
                        // that asks for nothing. The menu is the only thing
                        // here that follows a pointer, so it is asked; a move
                        // that changes no row paints nothing, because the
                        // terminal sends one per cell and a frame each would
                        // make the highlight cost more than it is worth.
                        //
                        // Asked only when a menu is up, because this arrives for
                        // every cell the pointer crosses and the size is an
                        // ioctl on a real terminal: with nothing open there is
                        // nothing to ask, and the pointer moves all day.
                        Click::Hover => {
                            if self.host.context_menu_open() {
                                if last_menu_hover != Some((x, y)) {
                                    last_menu_hover = Some((x, y));
                                    stale |= self.host.context_menu_hover(x, y, painted_size);
                                }
                            }
                            // A question is the other thing on screen that follows
                            // a pointer, and for the same reason: the row under
                            // the pointer is the row a click would take, and a
                            // highlight somewhere else while the pointer is
                            // somewhere is the panel lying about its own state.
                            //
                            // Free when no question is up — `asking` is a field
                            // read, not a size ioctl.
                            if self.host.asks.is_waiting() {
                                if let Some(row) = self.host.answer_row_at(x, y) {
                                    stale |= self.host.point_ask_at(row);
                                }
                            }
                            // The team panel lights the row under the pointer:
                            // the row a press would take.
                            if let Some(row) = self.host.team_row_at(x, y) {
                                stale |= self.host.point_team_at(row);
                            }
                            // And the settings panel, for the same reason: the
                            // row under the pointer is the row a press would arm,
                            // and a highlight somewhere else while the pointer is
                            // somewhere is the panel lying about its own state.
                            if self.host.settings_open() {
                                if let Some(row) = self.host.settings_row_at(x, y) {
                                    stale |= self.host.point_settings_at(row);
                                }
                            }
                            // And the providers panel.
                            if self.host.providers_open() {
                                if let Some(row) = self.host.providers_row_at(x, y) {
                                    stale |= self.host.point_providers_at(row);
                                }
                            }
                            // And the plugins panel.
                            if self.host.plugins_open() {
                                if let Some(row) = self.host.plugins_row_at(x, y) {
                                    stale |= self.host.point_plugins_at(row);
                                }
                            }
                            // And the tools panel.
                            if self.host.tools_open() {
                                if let Some(row) = self.host.tools_row_at(x, y) {
                                    stale |= self.host.point_tools_at(row);
                                }
                            }
                            // And the MCP panel, for the same reason: the row under
                            // the pointer is the row a press would take, and a
                            // highlight somewhere else while the pointer is somewhere
                            // is the panel lying about its own state.
                            if self.host.mcp_open() {
                                if let Some(row) = self.host.mcp_row_at(x, y) {
                                    stale |= self.host.point_mcp_at(row);
                                }
                            }
                            // And the rewind panel.
                            if self.host.rewind_open() {
                                if let Some(row) = self.host.rewind_row_at(x, y) {
                                    stale |= self.host.point_rewind_at(row);
                                }
                            }
                            if self.host.resume_open() {
                                if let Some(row) = self.host.resume_row_at(x, y) {
                                    if self.host.point_resume_at(row) {
                                        self.fetch_resume_preview();
                                        stale = true;
                                    }
                                }
                            }
                            if self.host.sheet_open() {
                                if let Some(row) = self.host.sheet_row_at(x, y) {
                                    stale |= self.host.point_sheet_at(row);
                                }
                            }
                            continue;
                        }
                        // Handled above, and never reached.
                        Click::RightPress | Click::MiddlePress => None,
                    };
                    if let Some(action) = action {
                        quit = self.act(action, &client);
                    }
                    stale = true;
                }
                // A password being asked for takes a paste before the composer
                // does, and this is why the arm is here rather than beside the
                // key one: without it a pasted password would land in the
                // draft, which is history, and which becomes a `UserMessage`
                // fact the moment it is sent. A password manager's paste is how
                // most people answer a prompt like this.
                Wake::Input(Input::Paste(text)) if self.host.secret_waiting() => {
                    self.host.secret_paste(&text);
                    stale = true;
                }
                Wake::Input(Input::Paste(text)) if self.host.sheet_open() => {
                    quit = self.act(Action::Paste(text), &client);
                    stale = true;
                }
                // A paste while a question is up is the question's, like every
                // key: words for its typing row when one is lit, and nothing
                // otherwise — the composer is off screen, so falling through
                // would be typing into something nobody can see.
                Wake::Input(Input::Paste(text))
                    if self.host.asks.is_waiting() && self.panel_mounted() =>
                {
                    stale |= self.host.ask_paste(&text);
                }
                // A paste while the providers panel is up belongs to the field
                // it is working in: the composer is off screen, so falling
                // through would be typing into something nobody can see.
                Wake::Input(Input::Paste(text)) if self.host.settings_open() => {
                    let mut moment = self.host.moment.write().expect("moment poisoned");
                    if let Some(panel) = moment.settings_panel.as_mut() {
                        stale |= crate::settings::paste(panel, &text);
                    }
                }
                Wake::Input(Input::Paste(text)) if self.host.providers_open() => {
                    stale |= self.host.providers_paste(&zeroize::Zeroizing::new(text));
                }
                // And a paste while the plugins panel is up: a marketplace
                // address is exactly the thing that arrives by paste, and
                // falling through would put it in a composer nobody can see.
                Wake::Input(Input::Paste(text)) if self.host.plugins_open() => {
                    stale |= self.host.plugins_paste(&text);
                }
                // And a paste while the tools panel is up: a tool name is
                // exactly the thing that arrives by paste.
                Wake::Input(Input::Paste(text)) if self.host.tools_open() => {
                    stale |= self.host.tools_paste(&text);
                }
                // And a paste while the MCP panel is up, on the same terms: a
                // server name is exactly the thing that arrives by paste, and
                // falling through would put it in a composer nobody can see.
                Wake::Input(Input::Paste(text)) if self.host.mcp_open() => {
                    stale |= self.host.mcp_paste(&text);
                }
                Wake::Input(Input::Paste(_))
                    if model_setup.as_ref().is_some_and(|setup| setup.required()) => {}
                Wake::Input(Input::Paste(text)) => {
                    quit = self.act(Action::Paste(text), &client);
                    stale = true;
                }
                // A password a blocked process is waiting on has the keyboard
                // before anything else — above a modal, because it is not one:
                // it is the field, it is one key from being refused, and a
                // `sudo` is holding the turn open until it is. Everything else
                // is swallowed rather than passed on, except explicit mouse
                // handoff/selection copy and text paste into this same field.
                // Ordinary composer actions must never receive these keys.
                Wake::Input(Input::Key(press)) if self.host.secret_waiting() => {
                    self.run_secret_key(press, &client);
                    stale = true;
                }
                // A modal has the keyboard while it is open, then the
                // question, then the ordinary bindings. Exactly one owner at a
                // time, decided here — that is what focus is.
                Wake::Input(Input::Key(press)) if self.host.overlays.is_open() => {
                    self.host.overlays.key(press);
                    stale = true;
                }
                // The composer's menu, above the question and the ordinary
                // bindings for the same reason the modal is: it was opened
                // deliberately, and what it is for is being read right now.
                Wake::Input(Input::Key(press)) if self.host.context_menu_open() => {
                    if let Some(crate::menu::Step::Picked(value)) =
                        self.host.context_menu_key(press)
                    {
                        quit = self.run_menu_item(&value, &client);
                    }
                    stale = true;
                }
                // The settings panel, while it is up. Above the question and
                // above the ordinary bindings for the reason the modal is: it
                // was opened deliberately, and what it is for is being worked in
                // right now. Below the modal, because a modal is a question the
                // screen cannot answer for the person.
                Wake::Input(Input::Key(press)) if self.host.settings_open() => {
                    stale |= self.run_settings_key(press);
                }
                // The providers panel, on the same terms: only one of the two is
                // ever up (`Host::toggle_providers`), so these two arms cannot
                // both match.
                Wake::Input(Input::Key(press)) if self.host.providers_open() => {
                    stale |= self.run_providers_key(press);
                }
                // And the plugins panel, on the same terms: at most one of the
                // three is ever up (`Host::toggle_plugins`).
                Wake::Input(Input::Key(press)) if self.host.plugins_open() => {
                    stale |= self.run_plugins_key(press);
                }
                // And the tools panel, on the same terms: at most one of the
                // four is ever up (`Host::toggle_tools`).
                Wake::Input(Input::Key(press)) if self.host.tools_open() => {
                    stale |= self.run_tools_key(press);
                }
                // And the MCP panel, on the same terms: at most one of the family
                // is ever up (`Host::toggle_mcp`).
                Wake::Input(Input::Key(press)) if self.host.mcp_open() => {
                    stale |= self.run_mcp_key(press);
                }
                // And the rewind panel, on the same terms: at most one of the
                // five is ever up (`Host::toggle_rewind`). Above the composer
                // for the reason all of them are — and it is also why a person
                // in this panel can press Esc without it reaching the
                // double-tap in `act`: the panel owns the key while it is up,
                // and Esc in there means "back a step", then "put it away".
                Wake::Copied { session, message } => {
                    if self.host.moment.read().expect("moment poisoned").viewing == session {
                        self.host.say(message, false);
                        stale = true;
                    }
                }
                Wake::Input(Input::Key(press)) if self.host.rewind_open() => {
                    stale |= self.run_rewind_key(press);
                }
                // And the resume panel, on the same terms: at most one of the
                // panels is ever up, and the one that is owns the keys — so Esc
                // in here means "put it away", not the composer's double-tap.
                Wake::Input(Input::Key(press)) if self.host.resume_open() => {
                    stale |= self.run_resume_key(press);
                }
                // And the bottom sheet, on the same terms: while it is up it owns
                // the keys, Esc included.
                Wake::Input(Input::Key(press)) if self.host.sheet_open() => {
                    stale |= self.run_sheet_key(press);
                }
                // And the background panel — except ctrl+c, which keeps its
                // meaning everywhere: the screen quits on it, which is what the
                // panel's own top line promises. ctrl+d is the panel's: two of
                // them drop the selected session, the gesture every panel takes
                // something away with.
                Wake::Input(Input::Key(press))
                    if self.host.bg_open()
                        && !self.host.asks.is_waiting()
                        && !(press.key == crate::surface::Key::Char('c')
                            && press.mods == crate::surface::Mods::CTRL) =>
                {
                    stale |= self.run_bg_key(press);
                }
                // A selected screen range is owned by copy, not by the question's
                // decline gesture or the composer's cancel gesture. Keep this after
                // the real panels above, so it cannot steal their Ctrl+C bindings.
                Wake::Input(Input::Key(press)) if self.ctrl_c_copies_selection(press) => {
                    quit = self.act(Action::CopySelection, &client);
                    stale = true;
                }
                // Paging the conversation, past a question that is up: reading
                // what it asks about is the reason to page back while it waits,
                // and the question has no use for these keys itself.
                Wake::Input(Input::Key(press))
                    if self.host.asks.is_waiting() && pages_the_conversation(press) =>
                {
                    // Only as a scroll: a keymap that rebinds the key to
                    // something else has not made it the question's business.
                    if let Some(
                        action @ (Action::Scroll(_)
                        | Action::PageScroll(_)
                        | Action::ScrollToBottom),
                    ) = self.keys.resolve(press)
                    {
                        quit = self.act(action, &client);
                    }
                    stale = true;
                }
                // A question on screen gets first refusal on every other key. It
                // is a panel riding the tail now, not a modal, so this is the only
                // place its keys are routed — and focus is still arbitration,
                // not composition: exactly one thing can hold it.
                Wake::Input(Input::Key(press)) if self.host.asks.is_waiting() => {
                    let holds = !self
                        .host
                        .moment
                        .read()
                        .expect("moment poisoned")
                        .input
                        .is_empty();
                    match route_ask_key(holds, !composer_on_screen, &press) {
                        AskKeyRoute::Composer(c) => {
                            // Through `act`, so the insert keeps its side
                            // effects, including resetting draft history.
                            quit = self.act(Action::Insert(c), &client);
                            stale = true;
                        }
                        AskKeyRoute::Panel => {
                            quit = self.answer_question(
                                press,
                                input_approval,
                                input_receipt.map(|receipt| receipt.presentation.id),
                            );
                            stale = true;
                        }
                    }
                }
                Wake::Input(Input::Key(press))
                    if press.key == crate::surface::Key::Esc
                        && model_setup
                            .as_ref()
                            .is_some_and(|setup| setup.cancel_login()) =>
                {
                    if !model_setup.as_ref().is_some_and(|setup| setup.required()) {
                        self.host.say(t(Msg::LoginCancelled).into_owned(), false);
                    }
                    stale = true;
                }
                Wake::Input(Input::Key(press))
                    if model_setup.as_ref().is_some_and(|setup| setup.required()) =>
                {
                    use crate::surface::{Key, Mods};
                    let setup = model_setup.as_ref().expect("setup is required");
                    match (press.key, press.mods) {
                        (Key::Char('c' | 'd'), Mods::CTRL) => quit = true,
                        (Key::Char('c'), Mods::NONE) => {
                            if let Some(crate::model_setup::SetupView::Authorize {
                                url: Some(url),
                                ..
                            }) = setup.view(self.surface.size().1)
                            {
                                self.copy_text(url, t(Msg::CopiedSelection).into_owned());
                            }
                        }
                        // 先不配:收起这一屏,回到平常的输入框。没有模型时那里本来
                        // 就会说清楚(`unready`),欢迎区列的 /login、/provider 也
                        // 从这一刻起打得进去。
                        (Key::Esc, Mods::NONE) if !setup.signing_in() => {
                            setup.ready();
                            self.host
                                .moment
                                .write()
                                .expect("moment poisoned")
                                .model_setup_required = false;
                        }
                        (key, Mods::NONE) if !setup.signing_in() => {
                            let choice = match key {
                                Key::Up | Key::Down => {
                                    setup.select(!setup.second());
                                    None
                                }
                                Key::Char('1') => Some(false),
                                Key::Char('2') => Some(true),
                                Key::Enter => Some(setup.second()),
                                _ => None,
                            };
                            if let Some(second) = choice {
                                setup.select(second);
                                let command = if second { "/provider" } else { "/login" };
                                match self.host.commands.dispatch(command, ctx).await {
                                    crate::command::Outcome::Do(action) => {
                                        quit = self.act(action, &client)
                                    }
                                    outcome => deliver(&self.host, &wake_tx, outcome),
                                }
                            }
                        }
                        _ => {}
                    }
                    stale = true;
                }
                Wake::Input(Input::Key(press))
                    if press.mods == crate::surface::Mods::ALT
                        && matches!(press.key, crate::surface::Key::Char('1' | '2'))
                        && composer_on_screen
                        && self
                            .host
                            .moment
                            .read()
                            .expect("moment poisoned")
                            .unready
                            .is_some() =>
                {
                    let command = if press.key == crate::surface::Key::Char('1') {
                        "/login"
                    } else {
                        "/provider"
                    };
                    match self.host.commands.dispatch(command, ctx).await {
                        crate::command::Outcome::Do(action) => quit = self.act(action, &client),
                        outcome => deliver(&self.host, &wake_tx, outcome),
                    }
                    stale = true;
                }
                // A reverse search owns the keyboard while it is up — the
                // letters included, which is what makes it a mode rather than a
                // list like the slash menu below. Above the menu because the
                // composer holds the *hit* while searching, and a hit that
                // happens to start with `/` would otherwise open a menu that
                // then ate the search's arrows.
                //
                // The keys it does not answer for close it and are then applied
                // the ordinary way, inside `run_search_key` — so nobody has to
                // learn a way out of it. See `crate::search`.
                Wake::Input(Input::Key(press)) if self.host.searching() => {
                    quit = self.run_search_key(press, &client);
                    stale = true;
                }
                // The slash menu, above the ordinary bindings for the keys it
                // owns — and only those. It is a list with a lit row, so up/down
                // walk it, tab completes onto the line, and esc puts it away.
                // Everything else, **enter included**, stays the composer's: the
                // menu puts a command on the line and enter sends what is on the
                // line, which is what keeps `/effort` reporting the current
                // level and a half-typed `/comp` reaching the dispatcher that
                // suggests `/compact`.
                Wake::Input(Input::Key(press))
                    if self.host.menu_open()
                        && (crate::menu::Slash::owns(press)
                            || (matches!(
                                press.key,
                                crate::surface::Key::Left | crate::surface::Key::Right
                            ) && press.mods == crate::surface::Mods::NONE
                                && self.host.menu_adjacent_tab(1).is_some())) =>
                {
                    quit = self.slash_menu_key(press, &client);
                    stale = true;
                }
                // The team panel, once Tab gave it the keyboard.
                Wake::Input(Input::Key(press)) if self.host.team_focused() => {
                    quit = self.team_key(press);
                    stale = true;
                }
                // Only for a team: background work alone lists rows here too,
                // and a `code-review` left running must not take Tab from the
                // suggestion and the mode switch — ↓ reaches it instead.
                Wake::Input(Input::Key(press))
                    if matches!(press.key, crate::surface::Key::Tab)
                        && press.mods == crate::surface::Mods::NONE
                        && self.host.team_has_members()
                        && self.host.focus_team() =>
                {
                    stale = true;
                }
                // ↓ with nowhere left to go — the caret on the draft's last row,
                // no history being walked, the conversation at its bottom —
                // steps down into the team panel, the way Claude Code's agent
                // list is reached. Anywhere ↓ still means something, it keeps
                // meaning it; Tab reaches the panel from anywhere when there is a team.
                Wake::Input(Input::Key(press))
                    if matches!(press.key, crate::surface::Key::Down)
                        && press.mods == crate::surface::Mods::NONE
                        && self.down_reaches_team()
                        && self.host.focus_team() =>
                {
                    stale = true;
                }
                // Plain Tab accepts the visible inline suggestion/history suffix.
                // Menus and team navigation keep precedence; completion beats the
                // optional plain-Tab mode shortcut only when text is accepted.
                Wake::Input(Input::Key(press)) if self.complete_with_tab(press) => {
                    stale = true;
                }
                // Shift+Tab steps the execution mode on, and plain Tab too where
                // `ui.mode_switch_key = "tab"` says so — the phone, where
                // Shift+Tab is undeliverable. Above the composer's own keys
                // because it is *not* one: which key it is depends on a live
                // setting, so it cannot be a row in the keymap.
                //
                // After the two arms above, deliberately. Plain Tab is already
                // the completion menu's and the team panel's, and both of those
                // are about a list that is up or a panel that was opened on
                // purpose; the mode is not, so it yields to them. Shift+Tab is
                // nobody else's, which is why it is the default.
                Wake::Input(Input::Key(press)) if self.is_mode_cycle_key(press) => {
                    quit = self.cycle_mode();
                    stale = true;
                }
                Wake::Input(Input::Key(press)) => {
                    if let Some(action) = self.keys.resolve(press) {
                        quit = self.act(action, &client);
                    }
                    stale = true;
                }
            }
            // Every way out — ctrl+c twice, ctrl+d, `/quit` — lands here as
            // `quit`. With background sessions still running it is asked about
            // once first: leaving stops them. A closed connection is not asked
            // about; there is nobody left to answer to.
            if quit && !closed && self.ask_before_quitting() {
                quit = false;
                stale = true;
            }
        }

        reader.abort();
        asks_pump.abort();
        host_pump.abort();
        work_pump.abort();
        if let Some(pump) = remote_pump {
            pump.abort();
        }
        // Refuse what is waiting and stop what is running, then wait for the
        // turn to say it has ended — but not forever: a tool that ignores its
        // cancel is not a reason to leave the terminal in the alternate screen.
        //
        // A question brought up from a background session is taken back first,
        // unanswered: refusing it would be deciding for that session, and the
        // host stops it on the way out anyway.
        if let Some(setup) = model_setup.as_ref() {
            setup.cancel_login();
        }
        self.host.withdraw_any_bg_question();
        self.host.asks.refuse_all();
        // And the password, for the same reason and with the same meaning: a
        // `sudo` waiting on an answer that is never coming holds the turn open,
        // and `None` is a refusal rather than a blank.
        self.host.refuse_secret();
        // The lead's turn is what the wait is for, whoever is on screen: the
        // turn events on this connection are the lead's, and a screen left on a
        // member used to stop only that member and then sit out the whole
        // timeout for a lead that was never asked. Quitting stops them all.
        let lead_busy = !client.root_settled();
        if lead_busy || !client.settled() {
            client.cancel_all();
        }
        if lead_busy {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while let Some(woke) = wake.recv().await {
                    if matches!(
                        woke,
                        Wake::Closed
                            | Wake::Event(AgentEvent::TurnComplete { .. } | AgentEvent::Cancelled)
                    ) {
                        break;
                    }
                }
            })
            .await;
        }
        client.shutdown();
        events_pump.abort();
        self.host.overlays.close_all();
        let result = match terminal_input_error {
            Some(error) => Err(format!("terminal input failed: {error}")),
            None => Ok(()),
        };
        self.surface.restore();
        result
    }
}

struct UpgradeProgressDisplay {
    tui: std::sync::Weak<Tui>,
    block: Mutex<Option<crate::block::BlockId>>,
}

impl crate::update::ProgressDisplay for UpgradeProgressDisplay {
    fn finish(&self) {
        let Some(tui) = self.tui.upgrade() else {
            return;
        };
        if let Some(id) = self.block.lock().expect("upgrade progress poisoned").take() {
            tui.host
                .stream
                .write()
                .expect("stream poisoned")
                .writer("upgrade-progress")
                .settle(id);
        };
    }
    fn draw(&self, frame: crate::update::ProgressFrame, finished: bool) {
        let Some(tui) = self.tui.upgrade() else {
            return;
        };
        let mut slot = self.block.lock().expect("upgrade progress poisoned");
        {
            let mut stream = tui.host.stream.write().expect("stream poisoned");
            let mut writer = stream.writer("upgrade-progress");
            let content: Arc<dyn crate::block::Content> =
                Arc::new(crate::update::ProgressBlock(frame));
            let id = match *slot {
                Some(id) if writer.amend(id, content.clone()) => id,
                _ => writer.open(crate::block::Coord::default(), content),
            };
            if finished {
                writer.settle(id);
                *slot = None;
            } else {
                *slot = Some(id);
            }
        }
        if let Some(sender) = tui.wake.lock().expect("wake poisoned").clone() {
            let _ = sender.send(Wake::Fact);
        };
    }
}

/// Shell jobs can exit in an idle conversation without sending a turn event.
/// Read the same live index as `/work`, off the render loop.
async fn watch_background_jobs(
    control: Arc<dyn HostControl>,
    host: Arc<Host>,
    wake: mpsc::UnboundedSender<Wake>,
) {
    use atomcode_host_api::BackgroundJobState;

    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            control.call(HostCommand::BackgroundJobs),
        )
        .await;
        let Ok(Ok(HostReply::BackgroundJobs { jobs })) = reply else {
            // A missed query does not say that the running jobs have stopped.
            continue;
        };
        let running = jobs
            .iter()
            .filter(|job| job.state == BackgroundJobState::Running || job.left_running)
            .count();
        let mut moment = host.moment.write().expect("moment poisoned");
        if moment.running_shell_jobs != running {
            moment.running_shell_jobs = running;
            let _ = wake.send(Wake::Fact);
        }
    }
}

#[cfg(test)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn shell_job_status_updates_while_the_conversation_is_idle() {
    use atomcode_host_api::{BackgroundJob, BackgroundJobState, HostError};

    struct JobIndex(Mutex<std::collections::VecDeque<Result<Vec<BackgroundJob>, HostError>>>);

    #[async_trait]
    impl HostControl for JobIndex {
        async fn call(&self, command: HostCommand) -> Result<HostReply, HostError> {
            assert!(matches!(command, HostCommand::BackgroundJobs));
            self.0
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(Vec::new()))
                .map(|jobs| HostReply::BackgroundJobs { jobs })
        }

        fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
            mpsc::unbounded_channel().1
        }
    }

    let job = |id: &str, state, left_running| BackgroundJob {
        job_id: id.into(),
        command: String::new(),
        state,
        started_at: 0,
        left_running,
        output_tail: String::new(),
    };
    let exited = BackgroundJobState::Exited { code: 0 };
    let cached = job("bg-1", exited, false);
    let control = Arc::new(JobIndex(Mutex::new(
        [
            Ok(vec![
                cached.clone(),
                job("bg-2", BackgroundJobState::Running, false),
                job("bg-3", exited, true),
            ]),
            Err(HostError::Unavailable),
            Ok(vec![cached.clone(), job("bg-3", exited, true)]),
            Ok(vec![cached, job("bg-3", exited, false)]),
        ]
        .into(),
    )));
    let host = Arc::new(Host::new(Arc::new(Modules::new()), default_layout()));
    let (wake, mut received) = mpsc::unbounded_channel();
    let pump = tokio::spawn(watch_background_jobs(control, host.clone(), wake));
    for expected in [2, 1, 0] {
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_millis(2500), received.recv()).await,
            Ok(Some(Wake::Fact))
        ));
        assert_eq!(host.moment.read().unwrap().running_shell_jobs, expected);
    }
    pump.abort();
}

impl Tui {
    fn ctrl_c_copies_selection(&self, press: crate::surface::KeyPress) -> bool {
        if press != crate::surface::KeyPress::ctrl('c') {
            return false;
        }
        let m = self.host.moment.read().expect("moment poisoned");
        match m.stream_selection {
            Some(sel) => sel.anchor != sel.head,
            None => m.selection.is_some_and(|sel| !sel.is_empty()),
        }
    }

    /// Whether a single press at `(x, y)` carries the held conversation
    /// selection on to it instead of starting a new one.
    ///
    /// With shift, always — where the terminal passes shift-click on at all.
    /// Without, only once an end of the selection has scrolled off screen:
    /// then the person has picked a start somewhere else and come here for the
    /// rest of it, and starting over would throw away the part they can no
    /// longer see. While the whole selection is still on screen a click means
    /// what it always has — put the selection away, or fold what it lands on.
    /// And it is a *click* that extends: a press that goes on to drag is a new
    /// selection, so for a plain press the release decides. Once: a selection a
    /// click has already carried on (`StreamSelection::extended`) still has an
    /// end off screen, and every click after would have extended it again.
    fn click_extends(&self, shift: bool, x: u16, y: u16) -> bool {
        let m = self.host.moment.read().expect("moment poisoned");
        let Some(sel) = m.stream_selection else {
            return false;
        };
        let Some(view) = self.host.block_view(self.surface.size(), &m) else {
            return false;
        };
        if view.row_at(y).is_none() || x < view.rect.x || x >= view.rect.right() {
            return false;
        }
        let on_screen = |row: usize| (view.top()..view.top() + view.rect.h as usize).contains(&row);
        shift || (!sel.extended && (!on_screen(sel.anchor.1) || !on_screen(sel.head.1)))
    }

    /// Serialize clipboard writes away from the UI event loop.
    fn copy_text(&self, text: String, label: String) {
        let Some(wake) = self.wake.lock().expect("wake poisoned").clone() else {
            // Before the event loop exists (scripted surfaces), complete inline.
            let how = self.surface.copy(&text);
            self.host.say(how.words(label), false);
            return;
        };
        let session = self
            .host
            .moment
            .read()
            .expect("moment poisoned")
            .viewing
            .clone();
        let mut worker = self.copy_worker.lock().expect("copy worker poisoned");
        if worker.is_none() {
            let (tx, rx) = std::sync::mpsc::sync_channel::<(String, String, String)>(8);
            let surface = self.surface.clone();
            if std::thread::Builder::new()
                .name("clipboard-copy".into())
                .spawn(move || {
                    for (text, label, session) in rx {
                        let message = surface.copy(&text).words(label);
                        if wake.send(Wake::Copied { session, message }).is_err() {
                            break;
                        }
                    }
                })
                .is_err()
            {
                self.host.say(t(Msg::CopyCouldNotStart).into_owned(), true);
                return;
            }
            *worker = Some(tx);
        }
        if worker
            .as_ref()
            .unwrap()
            .try_send((text, label, session))
            .is_err()
        {
            self.host.say(t(Msg::CopyCouldNotStart).into_owned(), true);
        }
    }

    fn scrollbar_input(&self, click: crate::surface::Click, x: u16, y: u16) -> bool {
        use crate::surface::Click;
        let mut held = self.scroll_drag.lock().expect("scroll drag poisoned");
        match click {
            Click::Press => {
                let Some(bar) = self.host.scrollbar_at(x, y) else {
                    *held = None;
                    self.host
                        .moment
                        .write()
                        .expect("moment poisoned")
                        .scrollbar_dragging = false;
                    return false;
                };
                let drag = bar.grab(y);
                *held = Some(drag);
                *self.pressed_at.lock().expect("press poisoned") = None;
                *self.extend_on_release.lock().expect("extend poisoned") = None;
                let mut m = self.host.moment.write().expect("moment poisoned");
                m.selection = None;
                m.stream_selection = None;
                m.edge_scroll = None;
                let max = self.host.scroll_limit(self.surface.size(), &m);
                m.scrollbar_dragging = click != Click::Release;
                crate::scrollbar::touch(&mut m);
                m.scroll = crate::moment::ScrollPos(drag.position(y).min(max));
                true
            }
            Click::Drag | Click::Release => {
                let Some(drag) = *held else {
                    return false;
                };
                let mut m = self.host.moment.write().expect("moment poisoned");
                let max = self.host.scroll_limit(self.surface.size(), &m);
                m.scrollbar_dragging = click != Click::Release;
                crate::scrollbar::touch(&mut m);
                m.scroll = crate::moment::ScrollPos(drag.position(y).min(max));
                if click == Click::Release {
                    *held = None;
                }
                true
            }
            _ => false,
        }
    }

    /// The mouse was handed back: the release of a drag under way will never be
    /// reported, so what waits for it stops here. A selection stays.
    fn end_drags(&self) {
        *self.scroll_drag.lock().expect("scroll drag poisoned") = None;
        let mut m = self.host.moment.write().expect("moment poisoned");
        m.edge_scroll = None;
        m.scrollbar_dragging = false;
    }

    /// Carry a conversation selection's head to the pointer, scrolling the
    /// view when the pointer is at the conversation's top or bottom row and
    /// there is more that way — the drag that runs past the edge of a screen.
    ///
    /// One row per call: the terminal reports a drag only when the pointer
    /// moves, so while it is held still at an edge the loop calls this again on
    /// a timer (`Moment::edge_scroll`) and the view keeps moving.
    ///
    /// `edge` off keeps the view still: a click that extends names the row it
    /// landed on, and scrolling under it would select the row after.
    fn drag_in_conversation(&self, m: &mut crate::moment::Moment, x: u16, y: u16, edge: bool) {
        let size = self.surface.size();
        let Some(view) = self.host.block_view(size, m) else {
            return;
        };
        let top_edge = view.rect.y;
        let bottom_edge = view.rect.y + view.rect.h.saturating_sub(1);
        let limit = self.host.scroll_limit(size, m);
        let up = edge && y <= top_edge && view.top() > 0 && m.scroll.0 < limit;
        let down = edge && y >= bottom_edge && m.scroll.0 > 0;
        if up {
            m.scroll = crate::moment::ScrollPos(m.scroll.0 + 1);
        } else if down {
            m.scroll = crate::moment::ScrollPos(m.scroll.0 - 1);
        }
        m.edge_scroll = (up || down).then_some((x, y));
        let view = if up || down {
            let Some(view) = self.host.block_view(size, m) else {
                return;
            };
            view
        } else {
            view
        };
        let y = y.clamp(top_edge, bottom_edge.max(top_edge));
        let row = view
            .row_at(y)
            .or_else(|| view.last().filter(|_| y >= view.rect.y));
        if let (Some(row), Some(sel)) = (row, m.stream_selection.as_mut()) {
            sel.head = (view.col_at(x), row);
        }
        // The screen selection follows, so what asks "is anything selected"
        // (the right-click menu) reads the drag rather than the press.
        if let Some(sel) = m.stream_selection {
            m.selection = Some(crate::moment::Selection {
                anchor: view.screen_of(sel.anchor),
                head: view.screen_of(sel.head),
            });
        }
    }

    /// Whether ↓ has nothing left to do short of the team panel below the
    /// composer: there is a team, the arrows are the composer's (no panel,
    /// menu, question or search has them — and the team panel does not have
    /// them already), the caret is on the draft's last row, no history is
    /// being walked, and the conversation is not scrolled back.
    fn down_reaches_team(&self) -> bool {
        if !self.arrows_reach_the_composer() {
            return false;
        }
        if self.caret_moves_within_draft(false) {
            return false;
        }
        let m = self.host.moment.read().expect("moment poisoned");
        m.history_at.is_none() && m.scroll.is_at_bottom() && crate::modules::team::running(&m)
    }

    /// Whether one ↑/↓ would move the caret inside a draft of several rows
    /// rather than leave it — so that, with the mouse handed back, a lone arrow
    /// still edits a multi-line draft and only an arrow with nowhere to go in it
    /// scrolls the conversation.
    fn caret_moves_within_draft(&self, up: bool) -> bool {
        let m = self.host.moment.read().expect("moment poisoned");
        let w = crate::modules::input::layout_width(&m, self.surface.size().0);
        let (row, _, rows) = crate::modules::input::caret_row(&m.input, m.caret, w);
        if up {
            row > 0
        } else {
            row + 1 < rows
        }
    }

    /// Whether an arrow key pressed now would reach the composer — nothing
    /// ahead of it in the key routing below would take it first. The same
    /// order as the routing, arm for arm; a new owner of the keyboard added
    /// there belongs here too, or the wheel scrolls under it.
    fn arrows_reach_the_composer(&self) -> bool {
        let up = crate::surface::KeyPress::plain(crate::surface::Key::Up);
        !(self.host.model_setup_required()
            || self.host.secret_waiting()
            || self.host.overlays.is_open()
            || self.host.context_menu_open()
            || self.host.settings_open()
            || self.host.providers_open()
            || self.host.plugins_open()
            || self.host.tools_open()
            || self.host.mcp_open()
            || self.host.rewind_open()
            || self.host.resume_open()
            || self.host.sheet_open()
            || self.host.bg_open()
            || self.host.asks.is_waiting()
            || self.host.searching()
            || (self.host.menu_open() && crate::menu::Slash::owns(up))
            || self.host.team_focused())
    }

    fn paint(&self, size: (u16, u16)) -> (Option<crate::ask::PresentedApproval>, bool) {
        self.name_the_window();
        // Where the pointer is, for the status row's marker: the surface is the
        // one that knows, and every way it changes (ctrl+g, `[ui] mouse`, the
        // terminal taking it back and it being taken again) ends in a paint.
        {
            let back = !self.surface.mouse();
            let mut m = self.host.moment.write().expect("moment poisoned");
            if m.mouse_handed_back != back {
                m.mouse_handed_back = back;
            }
        }
        let (frame, approval) = self.host.compose_with_approval(size);
        let approval = approval.filter(|_| !self.surface.showing_transcript());
        let composer = frame.part("input").is_some();
        self.surface.present(&frame);
        (approval, composer)
    }

    /// Put the session's name in the window title, when it has changed.
    ///
    /// Here rather than where the fact is folded, because the fact reaches a
    /// `Host` and the terminal belongs to the `Tui` — and because "when it
    /// changed" is a comparison against what this screen last said, which is
    /// this side's business. Costs one string compare a frame and writes
    /// nothing in the ordinary case.
    ///
    /// The title carries a status dot — `🟢` idle/success, `🟡` working or recovering,
    /// `🔴` failed or waiting on the person (a question or approval) — then the session's name, or the
    /// project directory for a window not yet named. The dot is the "红绿灯" the
    /// reference and Claude Code put in the tab so a glance at the strip says
    /// which session wants you.
    ///
    /// **What the dot is comes from [`Host::light`], not from a test written
    /// here.** Two answers to "what is this session doing" is one too many, and
    /// the one over there is the one a person can turn off
    /// (`crate::settings::STATUS_DOT`) and the one the criteria are written
    /// against. This end composes the string.
    ///
    /// The light is read every frame rather than folded into a fact: it is true
    /// of *now* — a question arrives, a turn starts, a stop lands — and a title
    /// that only moved when the session was renamed would be a dot that lies
    /// about the one thing it is for. The compare below keeps that free: the
    /// light joins the string, so a frame that changed nothing writes nothing.
    fn name_the_window(&self) {
        // The light first, then the moment: asking it under the moment's own
        // read guard would take that lock twice on one thread, and an `RwLock`
        // with a writer queued between the two reads is a deadlock, not a
        // slowdown.
        let light = self.host.light();
        let (title, cwd) = {
            let m = self.host.moment.read().expect("moment poisoned");
            (m.title.clone(), m.cwd.clone())
        };
        // The project directory is the fallback for a window not yet named —
        // which checkout this is, when the session has no title of its own. At
        // the filesystem root there is no project segment, so fall back to the
        // app rather than a bare dot.
        let base = crate::text::basename(&cwd);
        let fallback = if base.is_empty() { "AtomCode" } else { base };
        let wanted = crate::text::terminal_title(
            title.as_deref(),
            fallback,
            light.map(crate::text::Light::dot),
        );
        if wanted.is_empty() {
            return;
        }
        let mut said = self.named.lock().expect("named poisoned");
        if said.as_deref() == Some(wanted.as_str()) {
            return;
        }
        self.surface.set_title(&wanted);
        *said = Some(wanted);
    }

    /// The session's members, as their events have told them, onto the moment.
    ///
    /// Nothing is folded for a member: a member is created, opens a turn and
    /// is stopped without this conversation committing a single fact, and it
    /// must stay that way — a member's log is its own. What the screen knows of
    /// one is what the connection pushed about it.
    /// Bring `Moment::settings` in step with what the launcher reads.
    ///
    /// Asked when the panel opens and after every change, never per frame: the
    /// port may read a file, and a `render` that did filesystem work would
    /// break the purity the whole crate rests on. Reading through the port is
    /// the only way to learn the rows — the screen has no other road to the
    /// configuration, which is what keeps it an App apart (`docs/adr/0022` §3).
    ///
    fn accept_history(
        &self,
        session: &str,
        request: u64,
        initial: bool,
        cursor: Option<atomcode_kernel::session::history::Cursor>,
        result: Result<HostReply, atomcode_host_api::HostError>,
    ) -> bool {
        let on_screen = {
            let mut views = self.client.view.lock().expect("client poisoned");
            let on_screen = views.on_screen == session;
            let Some(view) = views.sessions.get_mut(session) else {
                return false;
            };
            if view.history_request != Some(request) {
                return false;
            }
            view.history_request = None;
            if !initial && view.history != cursor {
                return false;
            }
            on_screen
        };
        let (page, seed) = match result {
            Ok(HostReply::DisplayHistory { page, seed }) if page.session == session => (page, seed),
            other => {
                // A host without this optional display read still speaks the
                // existing full subscription protocol; never strand the screen.
                if initial {
                    self.client.subscribe_history(session, 0);
                }
                if let Err(error) = other {
                    let error = format!("{error:?}");
                    self.host.say(
                        pt(PMsg::SessionLoadFailed { error: &error }).into_owned(),
                        true,
                    );
                }
                return true;
            }
        };
        if initial {
            if on_screen {
                self.host.seed_history(&seed);
            }
            // Retain the lightweight seed for projections rebuilt when looking
            // at a team member and then returning to the lead.
            {
                let mut views = self.client.view.lock().expect("client poisoned");
                let view = views.sessions.get_mut(session).expect("checked session");
                view.history_seed = seed;
                view.events = view.history_seed.iter().map(Committed::logged).collect();
            }
            for event in page.events {
                self.on_event(AgentEvent::Fact(Box::new(event)));
            }
            {
                let mut views = self.client.view.lock().expect("client poisoned");
                let view = views.sessions.get_mut(session).expect("checked session");
                view.high = Some(page.through);
                view.history = page.older;
            }
            // Reading before subscribing closes the read/live gap: appends
            // during the read are replayed from the frozen high-water mark.
            self.client
                .subscribe_history(session, page.through.saturating_add(1));
        } else {
            if on_screen {
                self.host.prepend_history(&seed, &page.events);
            }
            let mut views = self.client.view.lock().expect("client poisoned");
            let view = views.sessions.get_mut(session).expect("checked session");
            let before = cursor.as_ref().expect("older page has a cursor").before;
            view.events.retain(|e| e.seq >= before);
            view.events.splice(
                0..0,
                seed.iter()
                    .map(Committed::logged)
                    .chain(page.events.iter().map(Committed::logged)),
            );
            view.history_seed = seed;
            view.history = page.older;
            drop(views);
            if on_screen {
                self.mark_undone();
            }
        }
        true
    }

    /// **True when the rows changed**, so a caller can tell "read them again"
    /// from "and they were different".
    fn refresh_settings(&self) -> bool {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return false;
        };
        // No port, no panel: a launcher that mounted the row without providing
        // `tui-settings` gets an empty list rather than a panic — the same
        // bargain every other absent seam strikes.
        let Some(port) = ctx.service::<crate::plugin::SettingsSvc>() else {
            return false;
        };
        self.host
            .set_history_layout_rows(port.history_replay_rows());
        self.client
            .history_enabled
            .store(port.history_replay_rows().is_some(), Ordering::SeqCst);
        let view = port.rows();
        let value = view
            .rows()
            .iter()
            .find(|row| row.id == crate::settings::NEWLINE_KEYS)
            .map(|row| row.value.as_str())
            .unwrap_or("default");
        if let Err(error) = crate::keymap::parse_newline_bindings(value)
            .and_then(|keys| self.keys.set_newline_bindings(keys))
        {
            self.host.say(
                t(Msg::KeybindingsError { error: &error }).into_owned(),
                true,
            );
        }
        let edit_key = view
            .rows()
            .iter()
            .find(|row| row.id == crate::settings::QUESTION_EDIT_KEY)
            .map(|row| row.value.as_str())
            .unwrap_or("ctrl+e");
        if let Err(error) = crate::keymap::parse_question_edit_key(edit_key) {
            self.host.say(
                t(Msg::KeybindingsError { error: &error }).into_owned(),
                true,
            );
        }
        let mut moment = self.host.moment.write().expect("moment poisoned");
        if let Some(sheet) = moment.asking.as_mut() {
            sheet.edit_key = crate::keymap::parse_question_edit_key(edit_key)
                .unwrap_or_else(|_| crate::surface::KeyPress::ctrl('e'));
        }
        if let Some(row) = view.rows().iter().find(|row| row.id == "ui.wrap_diff") {
            moment.clip_diff = row.value == "false";
            let wrap = !moment.clip_diff;
            if let Some(sheet) = moment.sheet.as_mut() {
                sheet.set_diff_wrap(wrap);
            }
        }
        // `[ui.footer]`: read here, with the other rows, so a `/config` change
        // shows on the very next frame. `/config` refuses a bad word before it
        // is written; one typed into the file by hand is skipped and logged.
        let value_of = |id: &str| {
            view.rows()
                .iter()
                .find(|row| row.id == id)
                .map(|row| row.value.as_str())
                .unwrap_or_default()
        };
        let (footer, problems) = crate::footer::Footer::read(
            value_of(crate::settings::FOOTER_SEGMENTS),
            value_of(crate::settings::FOOTER_COLORS),
        );
        for problem in problems {
            tracing::warn!(target: "atomcode::tui", "[ui.footer]: {problem}; skipped");
        }
        moment.footer = footer;
        if moment.settings == view {
            return false;
        }
        moment.settings = view;
        true
    }

    /// Bring `Moment::providers` in step with what the launcher reads.
    ///
    /// Asked when the panel opens and after every write, never per frame, for
    /// the reason [`Tui::refresh_settings`] is: the port reads a file, and a
    /// `render` that did filesystem work would break the purity the crate rests
    /// on. **True when the rows changed.**
    fn refresh_providers(&self) -> bool {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return false;
        };
        // No port, no rows: a launcher that mounted the panel without providing
        // `tui-providers` gets an empty list rather than a panic — the same
        // bargain every other absent seam strikes.
        let Some(port) = ctx.service::<crate::plugin::ProvidersSvc>() else {
            return false;
        };
        // The file says which model the *next* session starts on; this one may
        // have been switched with `/model` since. The screen knows that, so it
        // marks the row rather than asking the port to know it.
        //
        // Prefer the runtime selection reported by host control. Keep matching
        // it against the description's wire name: while a swap is in flight the
        // selection and description may arrive separately. Never infer an
        // account from the file's default when that wire name is ambiguous.
        let rows = port.rows();
        let wire = self.client.described().and_then(|d| d.model);
        let live = self
            .client
            .selection()
            .filter(|id| {
                rows.model(id)
                    .is_some_and(|row| wire.as_deref().is_none_or(|wire| row.model == wire))
            })
            .or(wire);
        let view = rows.with_current(live.as_deref());
        let moved = self.sync_provider_panel();
        self.host.show_providers(view) || moved
    }

    /// Run one key against the providers panel, and act on what it asked for.
    ///
    /// **True when a frame is owed.**
    fn run_providers_key(&self, press: crate::surface::KeyPress) -> bool {
        use crate::surface::{Key, Mods};
        if matches!(
            (press.key, press.mods),
            (
                Key::Char('v' | 'V'),
                Mods {
                    ctrl: true,
                    alt: false,
                    cmd: false,
                    ..
                }
            )
        ) && self.host.provider_form_open()
        {
            self.paste_clipboard_text(&self.client);
            return true;
        }
        // Only a form's write is put back when it fails, so the person need not
        // type it again. An add from a detail page keeps its failure on its own
        // row instead: putting back the panel as it stood before the press
        // would undo every cursor move made while the write was on its way.
        let before = if press.key == crate::surface::Key::Enter && self.host.provider_form_open() {
            self.host
                .moment
                .read()
                .expect("moment poisoned")
                .providers_panel
                .clone()
        } else {
            None
        };
        let returns_to_setup = press.key == crate::surface::Key::Esc && {
            let moment = self.host.moment.read().expect("moment poisoned");
            moment.model_setup_required
                && matches!(
                    moment.providers_panel.as_ref().and_then(|panel| panel.form.as_ref()),
                    Some(crate::providers::Form::Account(form)) if form.editing.is_none()
                )
        };
        // Whether this Enter is the add-and-use is the host's to say: the
        // person may have signed in, or another add claimed it, since the
        // panel last looked.
        self.sync_provider_panel();
        let (changed, asked) = self.host.providers_key(press);
        let Some(step) = asked else {
            if returns_to_setup {
                return self.host.toggle_providers() || changed;
            }
            return changed;
        };
        use crate::providers::Step;
        // The add-and-use claims the switch the moment it is sent — not when its
        // write lands — so which model ends up in use does not hang on which of
        // two adds' metadata came back first.
        let claim = match &step {
            Step::SaveModels { drafts } if drafts.len() == 1 && drafts[0].use_now => {
                let draft = &drafts[0];
                let request = self.client.claim_auto_use();
                self.host
                    .await_provider_switch(request, &draft.account, &draft.model);
                Some(ProviderClaim {
                    request,
                    instance: self.host.provider_instance().unwrap_or_default(),
                    session: self.client.session(),
                })
            }
            _ => None,
        };
        // A server row's add is in flight from here: recorded on the host, so a
        // panel closed and opened again still says 添加中… and refuses a second.
        if let Step::SaveModels { drafts } = &step {
            for draft in drafts {
                self.host.provider_add_started(&draft.account, &draft.model);
            }
        }
        let drafts = match &step {
            Step::SaveModel { id: None, draft } => std::slice::from_ref(draft),
            Step::SaveModels { drafts } => drafts.as_slice(),
            _ => &[],
        };
        if !drafts.is_empty() {
            let ctx = self.ctx.lock().expect("ctx poisoned").clone();
            let wake = self.wake.lock().expect("wake poisoned").clone();
            if let Some((job, wake)) = ctx
                .and_then(|ctx| ctx.service::<ProvidersSvc>())
                .and_then(|port| port.enrich_models(drafts))
                .zip(wake)
            {
                let after = self
                    .host
                    .moment
                    .read()
                    .expect("moment poisoned")
                    .providers_panel
                    .clone();
                let session = self.client.session();
                let generation = self.host.provider_generation(&drafts[0].account);
                tokio::spawn(async move {
                    let drafts = job.await;
                    let _ = wake.send(Wake::ProviderModelsEnriched {
                        original: step,
                        drafts,
                        before,
                        after,
                        session,
                        generation,
                        claim,
                    });
                });
                return true;
            }
        }
        self.finish_provider_step(step, before, claim);
        true
    }

    /// An add-and-use was written: switch to it — when the claim it took is
    /// still its own and the session is the one it was sent for. A claim taken
    /// back by an explicit switch since leaves the model saved and the session
    /// where the person put it.
    fn auto_use_after_add(
        &self,
        claim: ProviderClaim,
        account: String,
        id: String,
        effort: Option<String>,
    ) {
        self.refresh_providers();
        let switch = Some(id).filter(|_| {
            self.client.session() == claim.session && self.client.take_auto_use(claim.request)
        });
        let (Some(id), Some(ctx), Some(keys)) = (
            switch,
            self.ctx.lock().expect("ctx poisoned").clone(),
            self.wake.lock().expect("wake poisoned").clone(),
        ) else {
            self.client.release_auto_use(claim.request);
            self.host.clear_provider_switch(claim.request);
            return;
        };
        let commands = self.host.commands.clone();
        tokio::spawn(async move {
            let result = switch_and_set_level(&commands, &ctx, &id, effort.as_deref()).await;
            let _ = keys.send(Wake::ProviderSwitched {
                claim,
                account,
                id,
                result,
            });
        });
    }

    /// Put what the host knows back on the panel: whether Enter is the
    /// add-and-use, and which adds are in flight. A claim used up while the
    /// person had no model is free again once they have one.
    fn sync_provider_panel(&self) -> bool {
        if !self.host.provider_recovering() {
            self.client.settle_auto_use();
        }
        self.host
            .sync_provider_auto_use(self.client.auto_use_free())
    }

    /// An add-and-use's switch came back: say both halves, and — only for the
    /// very panel that is waiting on it — close it (switched) or rest on the
    /// added row with why (refused), where Enter tries the switch once more.
    fn provider_switched(
        &self,
        claim: &ProviderClaim,
        account: &str,
        id: &str,
        result: SwitchResult,
    ) {
        let refused = result.model.as_ref().err().map(String::as_str);
        // The claim's terminal state: used up when the switch went through,
        // free again when it was refused — and only if it is still this one's.
        match refused {
            None => self.client.auto_use_switched(claim.request),
            Some(_) => self.client.release_auto_use(claim.request),
        }
        self.host
            .provider_switch_answer(claim.request, claim.instance, account, id, refused);
        let (said, refused) = switch_said(&result);
        if !said.is_empty() {
            self.host.say(said, refused);
        }
        self.refresh_providers();
    }

    /// An add's metadata came back off the frame: write it — unless what it
    /// was aimed at has changed since.
    fn models_enriched(
        &self,
        original: crate::providers::Step,
        mut drafts: Vec<crate::providers::ModelDraft>,
        before: Option<crate::providers::Panel>,
        after: Option<crate::providers::Panel>,
        session: String,
        generation: u64,
        claim: Option<ProviderClaim>,
    ) {
        use crate::providers::Step;
        // The connection was saved again or the account deleted while the
        // metadata was on its way: the add was aimed at a connection that no
        // longer exists — and the port would re-create a deleted account to
        // hold it. Dropped, not written. Closing the panel is not a change: an
        // add the person confirmed still lands.
        let account = drafts
            .first()
            .map(|d| d.account.clone())
            .unwrap_or_default();
        if self.host.provider_generation(&account) != generation {
            if let Some(claim) = &claim {
                self.client.release_auto_use(claim.request);
                self.host.clear_provider_switch(claim.request);
            }
            self.host
                .say(t(Msg::ProviderConnectionChanged).into_owned(), true);
            return;
        }
        // Another session on screen: the write still lands, but it does not
        // take that session to the model.
        if self.client.session() != session {
            for draft in &mut drafts {
                draft.use_now = false;
            }
        }
        // A form is put back on failure only when the panel is still the one
        // that sent it.
        let still_here = self
            .host
            .moment
            .read()
            .expect("moment poisoned")
            .providers_panel
            == after;
        let step = match original {
            Step::SaveModel { id: None, draft } => Step::SaveModel {
                id: None,
                draft: drafts.pop().unwrap_or(draft),
            },
            Step::SaveModels { .. } => Step::SaveModels { drafts },
            step => step,
        };
        self.finish_provider_step(step, before.filter(|_| still_here), claim);
    }

    fn finish_provider_step(
        &self,
        step: crate::providers::Step,
        before: Option<crate::providers::Panel>,
        claim: Option<ProviderClaim>,
    ) {
        // An add-and-use writes like any add; the switch after it is decided by
        // the claim (`auto_use_after_add`), not by the draft.
        let (step, switch_to) = match (step, &claim) {
            (crate::providers::Step::SaveModels { mut drafts }, Some(_)) if drafts.len() == 1 => {
                let draft = &mut drafts[0];
                let wanted = (draft.account.clone(), draft.effort.clone());
                draft.use_now = false;
                (crate::providers::Step::SaveModels { drafts }, Some(wanted))
            }
            (step, _) => (step, None),
        };
        let key = match &step {
            crate::providers::Step::SaveAccount { draft, .. } => draft.key.clone(),
            crate::providers::Step::SaveModel { draft, .. } => draft.key.clone(),
            crate::providers::Step::SaveModels { drafts } => {
                drafts.first().and_then(|draft| draft.key.clone())
            }
            _ => None,
        };
        let is_write = matches!(
            &step,
            crate::providers::Step::SaveAccount { .. }
                | crate::providers::Step::SaveModel { .. }
                | crate::providers::Step::SaveModels { .. }
        );
        // An add from a server row: its in-flight mark is cleared however the
        // write ends, and a failure stays on the row to be tried again.
        let added = match &step {
            crate::providers::Step::SaveModels { drafts } if drafts.len() == 1 => {
                Some((drafts[0].account.clone(), drafts[0].model.clone()))
            }
            _ => None,
        };
        self.last_added.lock().expect("last added poisoned").take();
        let outcome = self.apply_provider_step(step);
        if let Some((account, model)) = &added {
            let settled = match &outcome {
                Ok(_) => Ok(()),
                Err(why) => Err(why.clone()),
            };
            self.host.provider_add_settled(account, model, settled);
        }
        if let (Some(claim), Some((account, effort))) = (claim, switch_to) {
            // The id the write answered with — not one looked up again by
            // account and name, which a hand-edited file could make ambiguous.
            let id = self.last_added.lock().expect("last added poisoned").take();
            match (&outcome, id) {
                (Ok(_), Some(id)) => self.auto_use_after_add(claim, account, id, effort),
                // Not written, so nothing to switch to: let go of the claim,
                // and only if it is still this add's.
                _ => {
                    self.client.release_auto_use(claim.request);
                    self.host.clear_provider_switch(claim.request);
                }
            }
        }
        match outcome {
            Ok(Some(said)) => self.host.say(&said, false),
            Ok(None) => {}
            Err(why) => {
                if is_write {
                    if let Some(panel) = before {
                        self.host.restore_provider_form(panel, key);
                    }
                }
                self.host.say(&why, true);
            }
        }
        self.refresh_providers();
    }

    /// Send one change over the providers seam, then tell the runtime.
    ///
    /// `Err` is the launcher's refusal, verbatim: a name the product will not
    /// take, a file it cannot write. This end does not second-guess it — the
    /// screen has no idea what the configuration accepts, which is the whole
    /// reason the port exists.
    ///
    /// Existing configuration edits request `HostCommand::Reload`. A new
    /// connection first saves its account without touching the live model;
    /// selecting a model then uses the existing `/model` command, whose runtime
    /// result reports activation separately from persistence.
    fn apply_provider_step(&self, step: crate::providers::Step) -> Result<Option<String>, String> {
        use crate::providers::Step;
        // Switching model is not a write at all: it is the gesture `/model <id>`
        // already is, dispatched as exactly that command so a panel and a typed
        // command cannot come to mean different things. A thinking level picked
        // one layer down rides the same road, as `/effort <level>` — the same
        // line a person would type, in the order they would type them.
        if let Step::Use { id, effort } = &step {
            let keys = self
                .wake
                .lock()
                .expect("wake poisoned")
                .clone()
                .ok_or_else(|| t(Msg::ScreenNotConnectedProviders).into_owned())?;
            let line = match effort {
                Some(level) => format!("/model {id} {level}"),
                None => format!("/model {id}"),
            };
            keys.send(Wake::Chose(Some(line)))
                .map_err(|_| t(Msg::ScreenNotConnectedProviders).into_owned())?;
            self.host.close_providers();
            return Ok(None);
        }
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return Err(t(Msg::ScreenNotConnectedProviders).into_owned());
        };
        let Some(port) = ctx.service::<crate::plugin::ProvidersSvc>() else {
            return Err(t(Msg::NoProviderPort).into_owned());
        };
        if let Step::DiscoverDraft { endpoint } = &step {
            let Some(request) = self.host.provider_discovery_id() else {
                return Ok(None);
            };
            if let Some(listing) = port.discover_ollama(endpoint) {
                let host = self.host.clone();
                let keys = self.wake.lock().expect("wake poisoned").clone();
                tokio::spawn(async move {
                    host.provider_draft_discovered(request, listing.await);
                    if let Some(keys) = keys {
                        let _ = keys.send(Wake::Fact);
                    }
                });
            } else {
                self.host.provider_draft_discovered(
                    request,
                    Err(t(Msg::ProviderDiscoverUnsupported).into_owned()),
                );
            }
            return Ok(None);
        }
        // Listing an endpoint's models writes nothing, so it is not followed by
        // a reload: the answer fills the picker the form put up, off the frame.
        if let Step::Discover { account } = step {
            let Some(request) = self.host.provider_listing_request(&account) else {
                return Ok(None);
            };
            let Some(listing) = port.discover(&account) else {
                self.host.providers_discovered(
                    &account,
                    request,
                    Err(t(Msg::ProviderDiscoverUnsupported).into_owned()),
                );
                return Ok(None);
            };
            let host = self.host.clone();
            let keys = self.wake.lock().expect("wake poisoned").clone();
            tokio::spawn(async move {
                let listed = listing.await;
                // A failure is drawn on the page, where the person is looking.
                host.providers_discovered(&account, request, listed);
                if let Some(keys) = keys {
                    let _ = keys.send(Wake::Fact);
                }
            });
            return Ok(None);
        }
        // What to check once the write has landed: the account, and the model
        // when a model was saved (see `Providers::probe`).
        let mut check: Option<(String, Option<String>)> = None;
        let said = match step {
            Step::Use { .. }
            | Step::Stay
            | Step::Close
            | Step::Discover { .. }
            | Step::DiscoverDraft { .. } => None,
            Step::SaveAccount {
                id: Some(id),
                draft,
                ..
            } => {
                port.edit_account(&id, &draft)?;
                check = Some((id.clone(), None));
                if let Some(step) = self.host.provider_account_changed(&id, false) {
                    if let Err(why) = self.apply_provider_step(step) {
                        self.host.say(&why, true);
                    }
                }
                Some(t(Msg::ProviderEdited { id: &id }).into_owned())
            }
            Step::SaveAccount {
                id: None,
                draft,
                listed,
            } => {
                let id = port.add_account(&draft)?;
                check = Some((id.clone(), None));
                // Straight into its page: an account with no model under it
                // cannot be talked to, so "what now" is answered by standing
                // where the models to add are listed.
                self.host.show_providers(port.rows());
                if let Some(step) = self.host.enter_provider_detail(&id, listed) {
                    if let Err(why) = self.apply_provider_step(step) {
                        self.host.say(&why, true);
                    }
                }
                Some(t(Msg::ProviderAddedAddModel { id: &id }).into_owned())
            }
            Step::SaveModel {
                id: Some(id),
                draft,
            } => {
                port.edit_model(&id, &draft)?;
                check = Some((draft.account.clone(), Some(id.clone())));
                Some(t(Msg::ProviderEdited { id: &id }).into_owned())
            }
            Step::SaveModel { id: None, draft } => {
                let first = !port
                    .rows()
                    .models()
                    .iter()
                    .any(|m| m.account == draft.account);
                let id = port.add_model(&draft)?;
                // Only an account's first model is checked: the account itself
                // was checked when it was saved, and a run of adds on its page
                // would otherwise send one probe per model.
                if first {
                    check = Some((draft.account.clone(), Some(id.clone())));
                }
                *self.last_added.lock().expect("last added poisoned") = Some(id.clone());
                Some(t(Msg::ProviderAdded { id: &id }).into_owned())
            }
            // A server row's add: through the write that refuses a model the
            // account already has, so the same row sent twice — from a panel
            // closed and opened again while the first was on its way — cannot
            // leave two entries for one model.
            Step::SaveModels { drafts } => {
                let first = drafts
                    .first()
                    .is_some_and(|d| !port.rows().models().iter().any(|m| m.account == d.account));
                let ids = port.add_models(&drafts)?;
                if let (true, Some(draft), Some(id)) = (first, drafts.first(), ids.first()) {
                    check = Some((draft.account.clone(), Some(id.clone())));
                }
                *self.last_added.lock().expect("last added poisoned") = ids.first().cloned();
                Some(
                    t(Msg::ProviderAdded {
                        id: &ids.join(", "),
                    })
                    .into_owned(),
                )
            }
            Step::DeleteAccount { id } => {
                port.delete_account(&id)?;
                self.host.provider_account_changed(&id, true);
                Some(t(Msg::ProviderDeletedWithModels { id: &id }).into_owned())
            }
            Step::DeleteModel { id } => {
                port.delete_model(&id)?;
                Some(t(Msg::ProviderDeleted { id: &id }).into_owned())
            }
        };
        self.reload_after_provider_change();
        if let Some((account, selection)) = check {
            if let Some(probe) = port.probe(&account, selection.as_deref()) {
                self.say_when_probed(probe);
            }
        }
        Ok(said)
    }

    /// Run a saved account's check off the frame, and say what it found.
    ///
    /// Said in two places, because the providers panel is up when it lands and
    /// covers the conversation. The tip row — above the panel, where the person
    /// is looking — says at once whether the account answered. When it did not,
    /// the reason and the base_url that does answer go into the conversation
    /// (`Host::said`), where they stay: the tip row holds one line and fades, and
    /// a person who saved a base_url missing its `/v1` has to be able to read
    /// which one to use whenever they look, rather than meet it later as a
    /// failed turn that never mentions the base_url. A pass adds nothing to the
    /// conversation — every save would otherwise leave a line behind.
    ///
    /// Only the newest check is said. A check can take seconds — longer when the
    /// first address times out and `/v1` is tried as well — and a person who
    /// fixes a base_url and saves again must not have the stale "failed" of the
    /// first save land over the second one's pass, or leave a failure in the
    /// conversation for a configuration that now works.
    fn say_when_probed(&self, probe: crate::providers::ProbeFuture) {
        use std::sync::atomic::Ordering;
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        let probes = self.probes.clone();
        let ticket = probes.fetch_add(1, Ordering::SeqCst) + 1;
        tokio::spawn(async move {
            let (said, fine) = probe.await;
            if probes.load(Ordering::SeqCst) != ticket {
                return;
            }
            if fine {
                host.say(t(Msg::ProviderProbePassed).into_owned(), false);
            } else {
                host.said(said, true);
                host.say_for(
                    t(Msg::ProviderProbeFailed).into_owned(),
                    true,
                    PROBE_NOTICE_MS,
                );
            }
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
    }

    /// Hand the runtime a reload after a provider changed.
    ///
    /// Fire and forget, on its own task, for the reason every other host command
    /// is: a reload rebuilds the graph, and a screen that blocked on it would
    /// stop painting while it did. A failure is said out loud rather than
    /// swallowed.
    fn reload_after_provider_change(&self) {
        let Some(control) = self.client.control() else {
            return;
        };
        let root = self.client.root();
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let outcome = control
                .call(atomcode_host_api::HostCommand::Reload { session: root })
                .await;
            if let Err(error) = outcome {
                host.say(
                    t(Msg::ConfigWrittenReloadFailed {
                        error: &format!("{error:?}"),
                    })
                    .into_owned(),
                    true,
                );
                if let Some(keys) = keys {
                    let _ = keys.send(Wake::Fact);
                }
            }
        });
    }

    /// Bring `Moment::plugins` in step with what the launcher reads.
    ///
    /// Asked when the panel opens and after every job lands, never per frame,
    /// for the reason [`Tui::refresh_providers`] is: the port reads files, and a
    /// `render` that did filesystem work would break the purity this crate rests
    /// on. **True when the rows changed.**
    fn refresh_plugins(&self) -> bool {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return false;
        };
        let Some(port) = ctx.service::<crate::plugin::PluginsSvc>() else {
            return false;
        };
        let view = port.rows();
        self.host.show_plugins(view)
    }

    /// Ask the host what the catalog looks like, and put it on screen.
    ///
    /// Out on a task rather than awaited here: it is a round trip to the tree,
    /// and the panel opens now.
    fn refresh_tools(&self) {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return;
        };
        let Some(port) = ctx.service::<crate::plugin::ToolCatalogSvc>() else {
            return;
        };
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            match port.list().await {
                Ok(view) => {
                    host.show_tools(view);
                }
                Err(why) => {
                    host.said(
                        t(Msg::ToolCatalogUnreadable { why: &why }).into_owned(),
                        true,
                    );
                }
            }
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
    }

    /// Ask what the MCP servers are, and put them on the panel.
    ///
    /// Out on a task rather than awaited here, for the reason
    /// [`Tui::refresh_tools`] gives: it is a round trip to the running tree, and
    /// the panel opens now — an empty table for the beat it takes, not a
    /// composer that will not take a key.
    fn refresh_mcp(&self) {
        self.refresh_mcp_request(true);
    }

    fn refresh_mcp_on(&self, _server: String) {
        self.refresh_mcp();
    }

    /// Serialized, bounded reads. Superseding a read aborts its task; dropping
    /// the TUI aborts it too. Replies also carry a panel/view/revision guard.
    fn refresh_mcp_request(&self, force: bool) {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            if force {
                self.host
                    .mcp_note(Some(t(Msg::ScreenNotConnectedAgent).into_owned()));
            }
            return;
        };
        let Some(port) = ctx.service::<crate::plugin::McpSvc>() else {
            if force {
                self.host.mcp_note(Some(t(Msg::NoMcpPort).into_owned()));
            }
            return;
        };
        let Some(request) = self.host.begin_mcp_request(force, false) else {
            return;
        };
        let mut slot = self.mcp_read.lock().expect("MCP read poisoned");
        slot.take();
        let flight = McpReadFlight {
            host: self.host.clone(),
            request,
        };
        let keys = self.wake.lock().expect("wake poisoned").clone();
        *slot = Some(McpReadJob(tokio::spawn(async move {
            let timeout = std::time::Duration::from_secs(5);
            let (view, mut error) = match tokio::time::timeout(timeout, port.list()).await {
                Ok(Ok(view)) => (Some(view), None),
                Ok(Err(error)) => (None, Some(error)),
                Err(_) => (None, Some(t(Msg::McpRefreshTimeout).into_owned())),
            };
            let detail = if view.is_some() {
                if let Some(server) = &flight.request.detail {
                    match tokio::time::timeout(timeout, port.detail(server)).await {
                        Ok(Ok(detail)) => Some(detail),
                        Ok(Err(why)) => {
                            error = Some(why);
                            None
                        }
                        Err(_) => {
                            error = Some(t(Msg::McpRefreshTimeout).into_owned());
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };
            flight
                .host
                .mcp_answer(&flight.request, view, detail, error, false);
            drop(flight);
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        })));
    }

    /// Ask the host again whether a turn would be taken, and put its answer on
    /// the tip row (`Moment::unready`): the reason while it still holds,
    /// nothing once it does not.
    fn recheck_readiness(&self, session: String) {
        let Some(control) = self.client.control() else {
            return;
        };
        let setup = self
            .ctx
            .lock()
            .expect("ctx poisoned")
            .as_ref()
            .and_then(|ctx| ctx.service::<ModelSetupSvc>());
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let (ready, unready) = match control
                .call(HostCommand::Readiness {
                    session: session.clone(),
                })
                .await
            {
                Ok(HostReply::Readiness {
                    ready: false, why, ..
                }) => (false, why),
                Ok(HostReply::Readiness { ready: true, .. }) => (true, None),
                _ => return,
            };
            let mut moment = host.moment.write().expect("moment poisoned");
            if moment.lead != session {
                return;
            }
            let finished = ready && moment.model_setup_required;
            if finished {
                if let Some(setup) = setup.as_ref() {
                    setup.ready();
                }
                moment.model_setup_required = false;
            }
            if moment.unready != unready || finished {
                moment.unready = unready;
                drop(moment);
                if let Some(keys) = keys {
                    let _ = keys.send(Wake::Fact);
                }
            }
        });
    }

    /// Ask the host which turns this session can go back to, and put the answer
    /// on the panel.
    ///
    /// Read when the panel opens and again after a rewind lands, never per
    /// frame: it is a round trip to the running tree (and, for the workspace
    /// half, to a checkpoint on disk), while `render` must stay pure.
    fn refresh_rewind(&self) {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            self.host.rewind_busy(None);
            self.host
                .say(t(Msg::ScreenNotConnectedRewind).into_owned(), true);
            return;
        };
        let Some(port) = ctx.service::<crate::plugin::RewindSvc>() else {
            self.host.rewind_busy(None);
            self.host.say(t(Msg::NoRewind).into_owned(), true);
            return;
        };
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            match port.points().await {
                Ok(view) => {
                    host.show_rewind(view);
                }
                Err(why) => {
                    host.said(
                        {
                            tracing::warn!(error = %why, "could not load rewind points");
                            t(Msg::RewindPointsUnreadable).into_owned()
                        },
                        true,
                    );
                }
            }
            // Whatever came back, the reading is over — including the failure,
            // which must not leave a panel saying "reading…" forever.
            host.rewind_busy(None);
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
    }

    /// Pull the rewind panel up (or put it away), and read the turns when it
    /// comes up.
    fn toggle_rewind_panel(&self) {
        if !self.host.toggle_rewind() {
            self.say(&t(Msg::NoRewindPanel));
            return;
        }
        if self.host.rewind_open() {
            self.refresh_rewind();
        }
    }

    /// Run one key against the rewind panel, and act on what it asked for.
    ///
    /// **True when a frame is owed.**
    fn run_rewind_key(&self, press: crate::surface::KeyPress) -> bool {
        let (changed, asked) = self.host.rewind_key(press);
        let Some(step) = asked else {
            return changed;
        };
        self.apply_rewind_step(step);
        true
    }

    /// Whether quitting has to wait for the person: background sessions are
    /// still running and they have not said yes yet. Puts the question up
    /// (once) when it does, through the same question panel an agent's
    /// questions use.
    fn ask_before_quitting(&self) -> bool {
        let running = {
            let m = self.host.moment.read().expect("moment poisoned");
            if m.bg_quit_confirmed {
                return false;
            }
            if m.bg_quit_asking {
                return true;
            }
            m.bg.running()
        };
        if running == 0 {
            return false;
        }
        self.host
            .moment
            .write()
            .expect("moment poisoned")
            .bg_quit_asking = true;
        let question = atomcode_harness::seams::Question {
            prompt: t(Msg::BgQuitQuestion { count: running }).into_owned(),
            options: vec![
                atomcode_harness::seams::Answer::labelled("quit", t(Msg::BgQuitConfirm)),
                atomcode_harness::seams::Answer::labelled("stay", t(Msg::BgQuitStay)),
            ],
            asker: None,
            about: None,
        };
        let answer = self.host.asks.push(question);
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let chosen = answer
                .await
                .ok()
                .flatten()
                .and_then(crate::ask::Reply::into_value);
            let quit = chosen.as_deref() == Some("quit");
            {
                let mut m = host.moment.write().expect("moment poisoned");
                m.bg_quit_asking = false;
                m.bg_quit_confirmed = quit;
            }
            // Yes goes out the way it came in; the loop stops the rest on its
            // way out (`client.shutdown()`, which the host takes as "stop them
            // all"). No — or Esc — leaves everything running.
            if let Some(keys) = keys {
                let _ = keys.send(if quit {
                    Wake::Act(Action::Quit)
                } else {
                    Wake::Fact
                });
            }
        });
        true
    }

    /// One key against the background panel.
    ///
    /// Everything it asks for is said as the command a person could type
    /// (`/resume <id>`, `/background <task>`, `/bg tell`, `/bg drop`), so the
    /// panel and a typed command cannot come to mean different things. Opening
    /// a session is the end of the panel's job; the rest keep it up.
    fn run_bg_key(&self, press: crate::surface::KeyPress) -> bool {
        let (changed, asked) = self.host.bg_key(press);
        let Some(step) = asked else {
            return changed;
        };
        self.run_bg_step(step);
        true
    }

    /// Carry out what the background panel asked for, as the command a person
    /// could type.
    fn run_bg_step(&self, step: crate::bg::Step) {
        use crate::bg::Step;
        let line = match step {
            Step::Open { id } => {
                if self.background_switching.load(Ordering::SeqCst) != 0 {
                    return;
                }
                let return_to = self.host.bg_return_to();
                let label = self
                    .host
                    .bg_name(&id)
                    .map(|(_, title)| title)
                    .unwrap_or_else(|| id.clone());
                self.host.close_bg();
                *self
                    .pending_background_switch
                    .lock()
                    .expect("background switch poisoned") =
                    return_to.map(|return_to| PendingBackgroundSwitch {
                        target: id.clone(),
                        return_to,
                        label,
                    });
                self.foreground_background(&id);
                return;
            }
            Step::Start { task } => format!("/background {task}"),
            Step::Tell { id, text } => format!("/bg tell {id} {text}"),
            Step::Drop { id } => format!("/bg drop {id}"),
            Step::Stay | Step::Close => return,
        };
        let keys = self.wake.lock().expect("wake poisoned").clone();
        if let Some(keys) = keys {
            let _ = keys.send(Wake::Chose(Some(line)));
        }
    }

    /// One key against the bottom sheet. A pick is dispatched as the command the
    /// row stands for ([`Self::pick_from_sheet`]).
    fn run_sheet_key(&self, press: crate::surface::KeyPress) -> bool {
        let (changed, picked) = self.host.sheet_key(press);
        match picked {
            Some((value, token)) => {
                self.pick_from_sheet(value, token);
                true
            }
            None => changed,
        }
    }

    /// A row picked out of the sheet, run as the command it is — a pick and the
    /// same command typed reach one implementation, the rule every panel keeps.
    ///
    /// The list stays up while the command runs, because what comes back is
    /// usually the sheet's next page: a file's diff out of `/diff`'s list, the
    /// next directory down out of `/cd`'s. When that page is text to read, the
    /// list goes behind it — Esc comes back to it with the cursor on the row
    /// that was picked. Anything else the command does (`/look`, `/cd` into a
    /// directory, a refusal) is the end of the list.
    ///
    /// Both land through `token` ([`crate::host::Host::settle_sheet_pick`]):
    /// only on the sheet that is still up and still waiting for this pick. A
    /// page that comes back after the list was put away is dropped — the
    /// person already said they were done with it. What the command said is
    /// still said: the command did run.
    fn pick_from_sheet(&self, value: String, token: u64) {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return;
        };
        let Some(keys) = self.wake.lock().expect("wake poisoned").clone() else {
            return;
        };
        let host = self.host.clone();
        tokio::spawn(async move {
            match host.commands.dispatch(&value, &ctx).await {
                crate::command::Outcome::Do(crate::keymap::Action::OpenSheet(sheet)) => {
                    if host.settle_sheet_pick(token, Some(sheet)) {
                        let _ = keys.send(Wake::Fact);
                    }
                }
                other => {
                    if host.settle_sheet_pick(token, None) {
                        let _ = keys.send(Wake::Fact);
                    }
                    deliver(&host, &keys, other);
                }
            }
        });
    }

    /// One key against the resume panel. The only thing it asks for is a resume,
    /// dispatched as the command `/resume <id>` already is — so a panel and a
    /// typed command cannot come to mean different things.
    fn run_resume_key(&self, press: crate::surface::KeyPress) -> bool {
        let (changed, asked) = self.host.resume_key(press);
        if let Some(crate::resume::Step::LoadAll(request)) = asked {
            let keys = self.wake.lock().expect("wake poisoned").clone();
            let session = self.client.session();
            let control = self.client.control();
            tokio::spawn(async move {
                let result = match control {
                    Some(control) => {
                        crate::commands::load_resume_list(&*control, None, &session).await
                    }
                    None => Err(t(Msg::NoHost).into_owned()),
                };
                if let Some(keys) = keys {
                    let _ = keys.send(Wake::ResumeList {
                        request,
                        session,
                        result,
                    });
                }
            });
            return true;
        }
        if let Some(crate::resume::Step::Delete { id }) = asked {
            self.delete_session(id);
            return true;
        }
        let command = match asked {
            Some(crate::resume::Step::Resume { id }) => format!("/resume {id}"),
            Some(crate::resume::Step::ResumeAcrossProjects { id }) => format!("/resume --all {id}"),
            _ => {
                self.fetch_resume_preview();
                return changed;
            }
        };
        let keys = self.wake.lock().expect("wake poisoned").clone();
        if let Some(keys) = keys {
            let _ = keys.send(Wake::Chose(Some(command)));
        }
        self.host.close_resume();
        true
    }

    /// Wait for the cursor to settle before asking the store.
    fn fetch_resume_preview(&self) {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return;
        };
        let Some(port) = ctx.service::<crate::plugin::ResumeSvc>() else {
            return;
        };
        let Some((id, request)) = self.host.resume_preview_wanted() else {
            return;
        };
        let ready = tokio::time::Instant::now() + RESUME_PREVIEW_DELAY;
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(ready).await;
            if !host.resume_preview_is_current(&id, request) {
                return;
            }
            let lines = port.preview(&id).await.unwrap_or_default();
            if host.show_resume_preview(&id, request, lines) {
                if let Some(keys) = keys {
                    let _ = keys.send(Wake::Fact);
                }
            }
        });
    }

    /// 把一个后台会话问询提到前台来：按需取回它的载荷与那个会话的日志尾巴，照屏幕上
    /// 一样的面板画出来，答完原样送回那个 runtime（`HostCommand::AnswerBackground`）。
    ///
    /// 只在屏幕上没有别的问询时才提（`Host::bg_question_wanted`，前台优先）。这一趟
    /// 无论成不成，「正在取」这件事都要有个了结，否则下一次没人再提它。
    fn pour_bg_question(&self) {
        let Some(session) = self.host.bg_question_wanted() else {
            return;
        };
        let Some(control) = self.client.control() else {
            // 没有宿主可问：把「在取」忘掉，别让它挡住以后的每一次。
            self.host.let_go_bg_question(&session);
            return;
        };
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        let repaint = {
            let keys = keys.clone();
            move || {
                if let Some(keys) = &keys {
                    let _ = keys.send(Wake::Fact);
                }
            }
        };
        // 再取一次，经由主循环（`Wake::PullBgQuestion`）—— 闸门仍是 `bg_question_wanted`。
        let pull_again = move |after: Option<std::time::Duration>| {
            if let Some(keys) = keys.clone() {
                tokio::spawn(async move {
                    if let Some(after) = after {
                        tokio::time::sleep(after).await;
                    }
                    let _ = keys.send(Wake::PullBgQuestion);
                });
            }
        };
        tokio::spawn(async move {
            let reply = control
                .call(HostCommand::BackgroundQuestion {
                    target: session.clone(),
                })
                .await;
            let (id, kind, payload, facts) = match reply {
                Ok(HostReply::BackgroundQuestion {
                    id,
                    kind,
                    payload,
                    facts,
                    ..
                }) => (id, kind, payload, facts),
                Err(atomcode_host_api::HostError::NotFound) => {
                    // 不在等了（或列表说在等、请求还没登记上）：记着的那一条也走了。取的
                    // 路上挡掉过一次列表变化，就替它再取一次 —— 那次变化可能正是请求登记上。
                    host.bg_question_gone(&session);
                    if host.let_go_bg_question(&session) {
                        pull_again(None);
                    }
                    return;
                }
                _ => {
                    // 这个宿主不认识这条命令（或别的失败）：当作没要过，**不**再取 ——
                    // 对着一个不支持的宿主取下去就是一个死循环。屏幕上照旧只有那一行
                    // 提示（设计 §5.3）。
                    host.let_go_bg_question(&session);
                    return;
                }
            };
            if host.bg_question_answered(&session, id) {
                // 刚在这块屏幕上答过的那一条：答案还在去那个会话的路上，宿主报回来的
                // 仍是它。别再摆一次；稍后再取一次（只这一次），看它后面还有没有。
                host.let_go_bg_question(&session);
                if host.bg_answered_repull_once() {
                    pull_again(Some(std::time::Duration::from_millis(300)));
                }
                return;
            }
            let events: Vec<LoggedEvent> = facts
                .into_iter()
                .map(|fact| LoggedEvent {
                    seq: fact.seq,
                    at: fact.at,
                    event: fact.event,
                })
                .collect();
            let batch = crate::ask::batch_for(&kind, &payload, &events);
            let single = match batch {
                Some(_) => None,
                None => crate::ask::question_for(&kind, &payload, &events),
            };
            if batch.is_none() && single.is_none() {
                // 这个屏幕画不出来：照前台的规矩 fail-closed 回 Null（不回，那个后台
                // 会话就永远挂着），并说一声 —— 不说，人只会看到它莫名其妙不动了。
                let _ = control
                    .call(HostCommand::AnswerBackground {
                        target: session.clone(),
                        id,
                        value: Value::Null,
                    })
                    .await;
                let repull = host.let_go_bg_question(&session);
                host.bg_question_done(&session, id);
                host.say(t(Msg::BgQuestionUnanswerable).into_owned(), false);
                repaint();
                if repull {
                    pull_again(None);
                }
                return;
            }
            // 取的路上人开始打字了（或前台来了问询）：这时弹出来，他接下来敲的键就成了
            // 回答。不摆；能接的那一刻（主循环的上升沿）再取。
            if !host.bg_question_ready() {
                host.let_go_bg_question(&session);
                return;
            }
            let who = match host.bg_name(&session) {
                Some((slot, title)) => t(Msg::BgAsker {
                    slot,
                    title: &title,
                })
                .into_owned(),
                None => session.clone(),
            };
            let target = session.clone();
            // 一次问几条：与屏幕自己那个会话的批问询走同一套（`crate::ask::batch_for`）。
            if let Some(questions) = batch {
                let n = questions.len();
                let questions = questions
                    .into_iter()
                    .map(|one| as_background_question(one, who.clone()))
                    .collect();
                let (ask, answer) = host.asks.push_batch_with_id(questions);
                if !host.bg_question_shown(&session, ask, id) {
                    // 取的路上这一趟已经被收回（列表变了、换了会话）：刚放上去的也收回，
                    // 不留一条没人会送回去的问询在屏幕上。
                    host.asks.withdraw(ask);
                    repaint();
                    if host.take_bg_repull() {
                        pull_again(None);
                    }
                    return;
                }
                repaint();
                tokio::spawn(async move {
                    // 收回去的那些：接收端是取消，什么都不发。
                    let Ok(mut replies) = answer.await else {
                        return;
                    };
                    replies.resize(n, None);
                    let answers: Vec<Value> =
                        replies.into_iter().map(crate::ask::declinable).collect();
                    let sent = control
                        .call(HostCommand::AnswerBackground {
                            target,
                            id,
                            value: serde_json::json!({ "responses": answers }),
                        })
                        .await;
                    if let Err(error) = sent {
                        host.say(bg_answer_failure(error), true);
                        repaint();
                    }
                });
                return;
            }
            let Some(asked) = single else {
                return;
            };
            let (ask, answer) = host.asks.push_with_id(as_background_question(asked, who));
            if !host.bg_question_shown(&session, ask, id) {
                host.asks.withdraw(ask);
                repaint();
                if host.take_bg_repull() {
                    pull_again(None);
                }
                return;
            }
            repaint();
            tokio::spawn(async move {
                // 收回去的：接收端是取消，什么都不发 —— 收回不是回答。
                let Ok(chosen) = answer.await else {
                    return;
                };
                let value = crate::ask::response_for(&kind, chosen);
                let sent = control
                    .call(HostCommand::AnswerBackground { target, id, value })
                    .await;
                // 没送到就明说（设计 §7）：人以为答了，那个会话其实没收到。
                if let Err(error) = sent {
                    host.say(bg_answer_failure(error), true);
                    repaint();
                }
            });
        });
    }

    /// Throw a stored session away, once the panel has asked twice.
    ///
    /// The panel stays up: deleting is something a person does to a list they
    /// are still reading, unlike resuming, which is the end of the list's job.
    /// The row goes when the host says it is gone — not before, or a failed
    /// delete would leave the screen showing a session that is still there.
    /// Look at the clipboard, off the loop, and offer a picture that has just
    /// arrived there (`crate::clip_hint` has the rules).
    ///
    /// `now` skips the spacing: coming back to the terminal is the moment, and
    /// waiting out the rest of a spacing would miss it. The read happens on a
    /// blocking thread (on some platforms it copies pixels) and the loop is
    /// woken only when the offer actually appears or goes.
    fn look_at_clipboard(&self, now: bool) {
        let ticket = {
            let mut m = self.host.moment.write().expect("moment poisoned");
            let at = tokio::time::Instant::now().into_std();
            if m.secret.is_some() || (!now && !m.clip.due(at)) {
                return;
            }
            m.clip.looking(at)
        };
        let surface = self.surface.clone();
        let host = self.host.clone();
        let wake = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let reader = surface.clone();
            let mark = tokio::task::spawn_blocking(move || reader.clipboard_image_mark())
                .await
                .ok()
                .flatten();
            // Nobody answered, which is not "the clipboard is empty": recording
            // it as empty would forget the picture already seen and offer it
            // again as new once the clipboard answers.
            if mark.is_none() && surface.clipboard_mark_unavailable() {
                return;
            }
            let showing = {
                let mut m = host.moment.write().expect("moment poisoned");
                let at = tokio::time::Instant::now().into_std();
                m.clip.found(mark, at, ticket);
                let showing = m.clip.showing(at);
                let changed = m.clipboard_hint != showing;
                m.clipboard_hint = showing;
                if changed {
                    if let Some(wake) = &wake {
                        let _ = wake.send(Wake::Fact);
                    }
                }
                showing
            };
            if !showing {
                return;
            }
            // And down again once its time is up — unless it was answered, or a
            // newer picture's offer has taken over, in which case that one's
            // own look put its own timer in.
            tokio::time::sleep(crate::clip_hint::SHOWN_FOR).await;
            let mut m = host.moment.write().expect("moment poisoned");
            if m.clipboard_hint && !m.clip.showing(tokio::time::Instant::now().into_std()) {
                m.clipboard_hint = false;
                if let Some(wake) = &wake {
                    let _ = wake.send(Wake::Fact);
                }
            }
        });
    }

    /// 把一段已经展开好的话作为人自己的消息发出去。
    ///
    /// 给 `Ctrl+X` 用:收走的那几句本来就是提交过一次的文本 —— 粘贴已经还原
    /// 过、图已经跟着那一次走了,所以这里不再碰附件队列。
    /// `/queue <text>`: the runtime keeps it and runs it as a turn of its own
    /// after the current one ends by itself (issue #1909). It is listed from the
    /// runtime's queue; kept with the steered lines too, so a stop hands it
    /// back to the composer like one of them.
    fn queue_after_turn(&self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            self.say(&t(Msg::QueueWhat));
            return;
        }
        let Some(control) = self.client.control() else {
            self.say(&t(Msg::NoHost));
            return;
        };
        let images = self.images_in(&text);
        let receipt = self.client.receipt();
        self.host.add_queued_after_turn(&receipt, &text);
        let host = self.host.clone();
        let session = self.client.root();
        tokio::spawn(async move {
            let answer = control
                .call(atomcode_host_api::HostCommand::Queue {
                    session,
                    receipt: receipt.clone(),
                    text,
                    images,
                })
                .await;
            if let Err(error) = answer {
                // Never reached the runtime: not waiting, and the words go
                // back where they came from.
                if let Some(text) = host.remove_queued(&receipt) {
                    host.restore_input(&text);
                }
                let reason = format!("{error:?}");
                host.say(t(Msg::QueueRefused { reason: &reason }).into_owned(), true);
            }
        });
    }

    /// The pictures `text`'s `[Image #N]` markers name, from this session's
    /// gallery rather than the composer's attachments.
    fn images_in(&self, text: &str) -> Vec<atomcode_kernel::message::ImageContent> {
        let m = self.host.moment.read().expect("moment poisoned");
        let mut seen = std::collections::HashSet::new();
        crate::attach::markers_in(text)
            .into_iter()
            .filter(|n| seen.insert(*n))
            .filter_map(|n| m.attachments.image_at(n).cloned())
            .collect()
    }

    fn submit_text(&self, text: String) -> Option<CommandId> {
        if text.trim().is_empty() {
            return None;
        }
        let images = {
            let mut m = self.host.moment.write().expect("moment poisoned");
            // 和一次普通提交一样:这是「最后发出去的那句」,下一次 Escape
            // 要把它退回来。
            m.last_sent = Some(Arc::new(text.clone()));
            m.interrupted = false;
            // 新的一句已经在路上:上一次停下欠着的撤回不再做 —— 撤回按回合往回退,
            // 会连这一句一起退掉。
            m.retract = None;
            // 图要再带一次:运行时撤回排队的那一条时,图是跟着一起撤的。
            // 按标记从本会话的图库里取,不经附件队列 —— 那里放的是输入框
            // 里正在写的那句的图,不是这句的。
            let mut seen = std::collections::HashSet::new();
            crate::attach::markers_in(&text)
                .into_iter()
                .filter(|n| seen.insert(*n))
                .filter_map(|n| m.attachments.image_at(n).cloned())
                .collect::<Vec<_>>()
        };
        Some(self.client.send(text, images))
    }

    /// Settle the lines the runtime withdrew: sent again, each on its own, after
    /// `Ctrl+X`; otherwise back into the composer.
    ///
    /// Only the first resend opens the turn — the runtime takes one message a
    /// step — so the rest wait in its inbox the way a line typed mid-turn does,
    /// and are listed the same way: a stop before they are folded in withdraws
    /// them too, and they come back like any other.
    ///
    /// Settling is also where the stop ends: whether or not it took anything
    /// back, what it asked for (`resend_withdrawn`) is spent here. Left set by a
    /// `Ctrl+X` that found nothing to withdraw, it made a later cancel that no
    /// one pressed — a model switch reconfiguring the turn — send lines again
    /// instead of handing them back.
    fn settle_withdrawn(&self) {
        let (withdrawn, resend) = {
            let mut m = self.host.moment.write().expect("moment poisoned");
            let resend = std::mem::take(&mut m.resend_withdrawn);
            m.stopping = false;
            if m.withdrawn.is_empty() {
                return;
            }
            let withdrawn: Vec<String> = std::mem::take(&mut m.withdrawn)
                .into_iter()
                .map(|line| line.text)
                .collect();
            (withdrawn, resend)
        };
        if !resend {
            self.hand_back(withdrawn);
            return;
        }
        for (at, text) in withdrawn.into_iter().enumerate() {
            let Some(id) = self.submit_text(text.clone()) else {
                continue;
            };
            if at > 0 {
                self.host.add_steering(&id, &text);
            }
        }
    }

    /// Put words a stop withdrew back into the composer: oldest first, ahead
    /// of anything being typed, which is where they stood in time.
    ///
    /// As they were sent, `[Image #N]` markers included — the next submit
    /// re-attaches those from the session's gallery, the way a line recalled
    /// with the up arrow does.
    fn hand_back(&self, queued: Vec<String>) {
        if queued.is_empty() {
            return;
        }
        {
            let mut m = self.host.moment.write().expect("moment poisoned");
            let restored = queued.join("\n");
            // Still at the head of the composer, what was handed back before is
            // older: these go after it (`Moment::handed_back_head`).
            let head = std::mem::take(&mut m.handed_back_head);
            // Whole lines only: a draft that merely begins with the same words
            // is the person's own, not what was handed back.
            let still_there = m
                .input
                .strip_prefix(head.as_str())
                .filter(|_| !head.is_empty())
                .and_then(|after| match after {
                    "" => Some(""),
                    _ => after.strip_prefix('\n'),
                })
                .map(str::to_string);
            let (head, rest) = match still_there {
                Some(rest) => (format!("{head}\n{restored}"), rest),
                None => (restored, m.input.clone()),
            };
            m.input = if rest.is_empty() {
                head.clone()
            } else {
                format!("{head}\n{rest}")
            };
            m.handed_back_head = head;
            m.caret = m.input.len();
            m.history_at = None;
            m.draft.clear();
        }
        self.refresh_menu();
    }

    /// 跑一条本机命令,把结果画出来,并把它攒给模型。
    ///
    /// **攒着,不当场发。** 人跑一条 `!` 不是在对模型说话,不该因此开一个
    /// 回合;但接下来那句「按上面那个报错改一下」指的就是它 —— 模型没见过
    /// 的话,那句话就是空的。所以结果跟着**下一条消息**一起过去。
    fn run_locally(
        &self,
        line: String,
        command: String,
        shell: std::sync::Arc<dyn crate::shell::Shell>,
    ) {
        use crate::content::{ShellOutput, ShellSaid};
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        // 人打的那一行,画成一条和人说的话同样的横条,但用 `!` 开头、品牌色 ——
        // 和输入框在 `!` 模式下的颜色一样,一眼看出这不是对模型说的话(Claude Code
        // 也这样)。底下紧贴着一块会长的输出,挂在工具结果的 `⎿` 上。一条跑了几秒的
        // 命令,期间屏上不该没有它的痕迹。
        let output = {
            let mut stream = host.stream.write().expect("stream poisoned");
            let mut w = stream.writer("commands");
            w.emit(
                crate::block::Coord::default(),
                Arc::new(ShellSaid(command.clone())),
            );
            w.open(
                crate::block::Coord::default(),
                Arc::new(ShellOutput::default()),
            )
        };
        // ↑ 能把它翻回来。历史是从日志折出来的,而 `!` 这一行不进日志,所以只有
        // 在这里记一笔;这一屏之内有效,resume 回来就没了。
        {
            let mut m = host.moment.write().expect("moment poisoned");
            if m.history.last() != Some(&line) {
                Arc::make_mut(&mut m.history).push(line);
            }
        }
        // 为哪个会话跑的、在哪儿跑:发起这一刻定下。一条命令能跑两分钟,期间
        // `/cd` 或 `/resume` 换了会话的话,它的结果不该跟着新会话的下一句话走。
        // 目录用宿主说的会话目录;还没答上来时用屏幕上那个——状态栏写着哪儿,
        // 就在哪儿跑,两者不分家。
        let (ran_for, ran_in) = {
            let m = host.moment.read().expect("moment poisoned");
            let dir = host
                .session_dir()
                .map(|dir| dir.to_string())
                .unwrap_or_else(|| m.cwd.clone());
            (m.lead.clone(), dir)
        };
        tokio::spawn(async move {
            let began = std::time::Instant::now();
            // 边跑边画,但不是每一行都重画一遍:一条打出几千行的命令,逐行把整块
            // 复制一次就是几千次复制。行先攒着,由一个 50ms 的钟去画 —— 而不是
            // 等下一行来了才画:一阵几行、然后安静下来的命令(`npm run dev` 的
            // 开场白),靠「来行才画」的话,那阵的后几行要等命令结束才出现。
            let shown = std::sync::Mutex::new((crate::shell::ShellLines::default(), false));
            let flush = || {
                let mut held = shown.lock().expect("shown poisoned");
                if !held.1 {
                    return;
                }
                held.1 = false;
                let content = Arc::new(ShellOutput {
                    lines: held.0.snapshot(),
                    ..ShellOutput::default()
                });
                drop(held);
                host.stream
                    .write()
                    .expect("stream poisoned")
                    .writer("commands")
                    .amend(output, content);
                if let Some(keys) = &keys {
                    let _ = keys.send(Wake::Fact);
                }
            };
            let take = |piece: String| {
                let mut held = shown.lock().expect("shown poisoned");
                held.0.push(piece);
                held.1 = true;
            };
            let running = shell.run_streaming_in(
                (!ran_in.is_empty()).then(|| std::path::Path::new(&ran_in)),
                &command,
                crate::shell::WITHIN,
                &take,
            );
            tokio::pin!(running);
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(50));
            let ran = loop {
                tokio::select! {
                    ran = &mut running => break ran,
                    _ = tick.tick() => flush(),
                }
            };
            let mut shown = std::mem::take(&mut shown.lock().expect("shown poisoned").0);
            // 什么都没流出来、却有输出:命令根本没起来(找不到 shell、目录不对),
            // 那句原因只在 `ran.output` 里。不画它的话,人只看到一个「退出码 —」。
            if shown.is_empty() && !ran.output.trim().is_empty() {
                for line in ran.output.trim_end().lines() {
                    shown.push(line.to_string());
                }
            }
            let mut lines = shown.snapshot();
            if ran.failed() && !ran_in.is_empty() {
                lines.push(t(Msg::ShellWorkingDir { dir: &ran_in }).into_owned());
            }
            let tail = match (ran.timed_out, ran.code) {
                (true, _) => Some(
                    t(Msg::ShellTimedOut {
                        secs: crate::shell::WITHIN.as_secs(),
                    })
                    .into_owned(),
                ),
                (false, Some(0)) if lines.is_empty() => Some(t(Msg::ShellSaidNothing).into_owned()),
                (false, Some(0)) => None,
                (false, code) => Some(
                    t(Msg::ShellFailed {
                        code: &code.map(|c| c.to_string()).unwrap_or_else(|| "—".into()),
                    })
                    .into_owned(),
                ),
            };
            {
                let mut stream = host.stream.write().expect("stream poisoned");
                let mut w = stream.writer("commands");
                w.amend(
                    output,
                    Arc::new(ShellOutput {
                        lines,
                        tail,
                        failed: ran.failed(),
                    }),
                );
                w.settle(output);
            }
            // 收尾一行,和回合结束那行同一个样子:`✻ Done 10:38 · 12.4s`。
            //
            // 只在没有回合在跑时画。`!` 在模型回答到一半时也能跑,而回合结束行
            // 的词里本来就有 `Done`:半路冒出一行 `✻ Done …`,读起来就是「这一轮
            // 答完了」,而模型还在说。那时收尾的是那个回合自己的那一行。
            let in_turn = {
                let m = host.moment.read().expect("moment poisoned");
                m.turn_open || m.activity != crate::moment::Activity::Idle
            };
            if !in_turn {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64);
                host.stream
                    .write()
                    .expect("stream poisoned")
                    .writer("commands")
                    .emit(
                        crate::block::Coord::default(),
                        Arc::new(crate::content::ShellDone {
                            ended_at: crate::content::clock_of(now_ms),
                            elapsed_ms: began.elapsed().as_millis() as u64,
                        }),
                    );
            }
            // 模型那一份用原始输出,不带屏幕上那句评语。攒着,跟下一条
            // 消息一起过去。
            {
                let mut m = host.moment.write().expect("moment poisoned");
                if m.lead == ran_for {
                    m.pending_context
                        .push(crate::shell::as_context(&command, &ran.output));
                }
            }
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
    }

    fn delete_session(&self, id: String) {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            self.host
                .say(t(Msg::ScreenNotConnectedRewind).into_owned(), true);
            return;
        };
        let Some(port) = ctx.service::<crate::plugin::ResumeSvc>() else {
            self.host.say(t(Msg::NoResumeStore).into_owned(), true);
            return;
        };
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let said = match port.delete(&id).await {
                Ok(()) => {
                    host.forget_resume(&id);
                    t(Msg::ResumeDeleted { id: &id }).into_owned()
                }
                Err(why) => t(Msg::ResumeDeleteFailed { why: &why }).into_owned(),
            };
            host.say(said, true);
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
    }

    /// Send one rewind over the seam.
    ///
    /// **The panel goes away when it lands, and the words come back to the
    /// composer** — the same ending `/undo` has (`docs/adr/0024` §17): what the
    /// person said in the turn that was taken back is put where they type, to
    /// change and send again. A failure keeps the panel up with the reason on
    /// it, because the next thing to do is still in there.
    fn apply_rewind_step(&self, step: crate::rewind::Step) {
        use crate::rewind::Step;
        let Step::Go { turn, scope } = step else {
            return;
        };
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            self.host.rewind_busy(None);
            self.host
                .say(t(Msg::ScreenNotConnectedRewind).into_owned(), true);
            return;
        };
        let Some(port) = ctx.service::<crate::plugin::RewindSvc>() else {
            self.host.rewind_busy(None);
            self.host.say(t(Msg::NoRewind).into_owned(), true);
            return;
        };
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let done = port.rewind(turn, scope).await;
            // The panel first: whatever happened, that trip is over.
            host.rewind_busy(None);
            match done {
                Ok(done) => {
                    host.close_rewind();
                    host.said(
                        t(Msg::RewindRestored { files: done.files }).into_owned(),
                        false,
                    );
                    if let Some(prompt) = done.prompt.filter(|p| !p.is_empty()) {
                        if let Some(keys) = keys.as_ref() {
                            // Through the loop rather than into the moment from
                            // here: putting words where a person types is an
                            // action, and actions have one implementation
                            // (`act`) whether a key, a command or this asked
                            // for them.
                            let _ = keys.send(Wake::Act(Action::Paste(prompt)));
                        }
                    }
                }
                Err(why) => {
                    host.rewind_note(Some(crate::rewind::failure(&why)));
                }
            }
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
    }

    /// Run one key against the tools panel, and act on what it asked for.
    ///
    /// **True when a frame is owed.**
    fn run_tools_key(&self, press: crate::surface::KeyPress) -> bool {
        let (changed, asked) = self.host.tools_key(press);
        let Some(step) = asked else {
            return changed;
        };
        self.apply_tools_step(step);
        true
    }

    /// Send one switch over the seam.
    ///
    /// The port answers with the catalog **after** the switch, so the panel
    /// draws what happened rather than what it asked for — a tool the config
    /// excluded, or a pattern that matched nothing, comes back unchanged and
    /// the screen says so by simply not moving.
    fn apply_tools_step(&self, step: crate::tools::Step) {
        use crate::tools::Step;
        let Step::Switch { pattern, on } = step else {
            return;
        };
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            self.host.tools_busy(None);
            self.host
                .say(t(Msg::ScreenNotConnectedTools).into_owned(), true);
            return;
        };
        let Some(port) = ctx.service::<crate::plugin::ToolCatalogSvc>() else {
            self.host.tools_busy(None);
            self.host.say(t(Msg::NoToolCatalog).into_owned(), true);
            return;
        };
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let done = port.switch(&pattern, on).await;
            // The panel first: whatever happened, it is over.
            host.tools_busy(None);
            match done {
                Ok(view) => {
                    host.show_tools(view);
                }
                Err(why) => {
                    host.tools_note(Some(t(Msg::SwitchFailed { why: &why }).into_owned()));
                }
            }
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
    }

    /// Run one key against the MCP panel, and act on what it asked for.
    ///
    /// **True when a frame is owed.**
    fn run_mcp_key(&self, press: crate::surface::KeyPress) -> bool {
        let was_detail = self
            .host
            .moment
            .read()
            .expect("moment poisoned")
            .mcp_panel
            .as_ref()
            .is_some_and(|p| p.level == crate::mcp::Level::Detail);
        let (changed, asked) = self.host.mcp_key(press);
        let now_list = self
            .host
            .moment
            .read()
            .expect("moment poisoned")
            .mcp_panel
            .as_ref()
            .is_some_and(|p| p.level == crate::mcp::Level::List);
        if !self.host.mcp_open() {
            self.mcp_read.lock().expect("MCP read poisoned").take();
        }
        if was_detail && now_list {
            self.refresh_mcp();
        }
        let Some(step) = asked else {
            return changed;
        };
        self.apply_mcp_step(step);
        true
    }

    /// Send one look, or one action, over the seam.
    ///
    /// The two answers are not the same shape. A detail is one server's page and
    /// goes onto the rows the panel already has ([`Host::mcp_detail`]); an action
    /// answers with the directory **after** it happened — trust is a whole-project
    /// fact, so the list is the more useful answer either way, and the panel draws
    /// what happened rather than what was asked for.
    ///
    /// `Stay` and `Close` never arrive here: [`crate::mcp::key`] keeps those to
    /// itself, and [`Host::mcp_key`] has already acted on them.
    fn apply_mcp_step(&self, step: crate::mcp::Step) {
        use crate::mcp::Step;
        if matches!(step, Step::Refresh | Step::OpenDetail { .. }) {
            self.refresh_mcp();
            return;
        }
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            self.host.mcp_busy(None);
            self.host
                .mcp_note(Some(t(Msg::ScreenNotConnectedAgent).into_owned()));
            return;
        };
        let Some(port) = ctx.service::<crate::plugin::McpSvc>() else {
            self.host.mcp_busy(None);
            self.host.mcp_note(Some(t(Msg::NoMcpPort).into_owned()));
            return;
        };
        if let Step::Cancel = step {
            port.cancel();
            return;
        }
        let Step::Act { server, action } = step else {
            return;
        };
        let Some(request) = self.host.begin_mcp_request(true, true) else {
            return;
        };
        self.mcp_read.lock().expect("MCP read poisoned").take();
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let done = port.act(&server, action).await;
            if !request.matches(&host.moment.read().expect("moment poisoned")) {
                return;
            }
            let (view, mut error) = match done {
                Ok(view) => (Some(view), None),
                Err(error) => {
                    // A failed reconnect has withdrawn the old tools too.
                    let view = if action == crate::mcp::Action::Reconnect {
                        tokio::time::timeout(std::time::Duration::from_secs(5), port.list())
                            .await
                            .ok()
                            .and_then(Result::ok)
                    } else {
                        None
                    };
                    (view, Some(error))
                }
            };
            let detail = if view.is_some() && request.detail.as_deref() == Some(server.as_str()) {
                match tokio::time::timeout(std::time::Duration::from_secs(5), port.detail(&server))
                    .await
                {
                    Ok(Ok(detail)) => Some(detail),
                    Ok(Err(why)) => {
                        if error.is_none() {
                            error = Some(why);
                        }
                        None
                    }
                    Err(_) => {
                        if error.is_none() {
                            error = Some(t(Msg::McpRefreshTimeout).into_owned());
                        }
                        None
                    }
                }
            } else {
                None
            };
            host.mcp_answer(&request, view, detail, error, true);
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
    }

    /// Run one key against the plugins panel, and act on what it asked for.
    ///
    /// **True when a frame is owed.**
    fn run_plugins_key(&self, press: crate::surface::KeyPress) -> bool {
        let (changed, asked) = self.host.plugins_key(press);
        let Some(step) = asked else {
            return changed;
        };
        self.apply_plugins_step(step);
        true
    }

    /// Send one plugin change over the seam.
    ///
    /// **Unlike the providers panel, this does not block on the write.** Every
    /// one of these is a `git` — a clone, a pull, a copy of a tree — and the
    /// difference between one second and ten is the network. So the panel is
    /// told a job started, the work goes out on its own task, and what comes
    /// back is said into the conversation. Until it lands the panel takes no key
    /// but Esc (`crate::plugins::key`), because every other key would start a
    /// second job while the first is still cloning.
    ///
    /// **Writing to disk is not making it so.** A plugin brings skills, commands
    /// and hooks, and none of them reach the running agent until the graph is
    /// built again — so every job that landed is followed by
    /// `HostCommand::Reload`, the same road the settings and providers panels
    /// take.
    fn apply_plugins_step(&self, step: crate::plugins::Step) {
        use crate::plugins::Step;
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            self.host
                .say(t(Msg::ScreenNotConnectedPlugins).into_owned(), true);
            return;
        };
        let Some(port) = ctx.service::<crate::plugin::PluginsSvc>() else {
            self.host.say(t(Msg::NoPluginPort).into_owned(), true);
            return;
        };
        // Giving up on a job is not a job of its own: the work is still out
        // there, and what this does is tell the port that whatever lands is no
        // longer wanted. The port is the only one that can undo it.
        if let Step::Cancel { job } = &step {
            port.cancel(job);
            self.host
                .said(t(Msg::PluginJobCancelled).into_owned(), false);
            self.refresh_plugins();
            return;
        }
        let (what, job) = match &step {
            Step::Install {
                plugin,
                marketplace,
                ..
            } => (
                t(Msg::PluginInstallingAt {
                    plugin,
                    marketplace,
                })
                .into_owned(),
                format!("{plugin}@{marketplace}"),
            ),
            Step::Update {
                plugin,
                marketplace,
                ..
            } => (
                t(Msg::PluginUpdatingAt {
                    plugin,
                    marketplace,
                })
                .into_owned(),
                format!("{plugin}@{marketplace}"),
            ),
            Step::Uninstall {
                plugin,
                marketplace,
                ..
            } => (
                t(Msg::PluginUninstallingAt {
                    plugin,
                    marketplace,
                })
                .into_owned(),
                format!("{plugin}@{marketplace}"),
            ),
            Step::Trust {
                plugin,
                marketplace,
                ..
            } => (
                format!(
                    "{} {plugin}@{marketplace}…",
                    t(if marketplace == crate::plugins::DSH_SOURCE {
                        Msg::DshTrustAction
                    } else {
                        Msg::PluginActionTrust
                    })
                ),
                format!("trust:{plugin}@{marketplace}"),
            ),
            Step::Untrust {
                plugin,
                marketplace,
            } => (
                format!(
                    "{} {plugin}@{marketplace}…",
                    t(if marketplace == crate::plugins::DSH_SOURCE {
                        Msg::DshUntrustAction
                    } else {
                        Msg::PluginActionUntrust
                    })
                ),
                format!("untrust:{plugin}@{marketplace}"),
            ),
            Step::AddMarket { url } => (
                t(Msg::MarketFetching { what: url }).into_owned(),
                format!("market:{url}"),
            ),
            Step::UpdateMarket { name } => (
                t(Msg::MarketUpdating { what: name }).into_owned(),
                format!("market:{name}"),
            ),
            Step::RemoveMarket { name } => (
                t(Msg::MarketRemoving { what: name }).into_owned(),
                format!("market:{name}"),
            ),
            Step::Stay | Step::Close | Step::Cancel { .. } => return,
        };
        self.host
            .plugins_busy(Some(crate::plugins::Busy { what, job }));
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        let control = self.client.control();
        let root = self.client.root();
        tokio::spawn(async move {
            let done = match step {
                Step::Install {
                    plugin,
                    marketplace,
                    scope,
                } => port.install(&plugin, &marketplace, scope).await,
                Step::Update {
                    plugin,
                    marketplace,
                    scope,
                } => port.update(&plugin, &marketplace, scope).await,
                Step::Uninstall {
                    plugin,
                    marketplace,
                    scope,
                } => port.uninstall(&plugin, &marketplace, scope).await,
                Step::Trust {
                    plugin,
                    marketplace,
                    digest,
                } => port.trust(&plugin, &marketplace, digest.as_deref()).await,
                Step::Untrust {
                    plugin,
                    marketplace,
                } => port.untrust(&plugin, &marketplace).await,
                Step::AddMarket { url } => port.add_market(&url).await,
                Step::UpdateMarket { name } => port.update_market(&name).await,
                Step::RemoveMarket { name } => port.remove_market(&name).await,
                Step::Stay | Step::Close | Step::Cancel { .. } => return,
            };
            // The panel first: whatever happened, it is over, and a panel still
            // saying "installing…" after the line that says it failed is a panel
            // that has to be closed to be believed.
            host.plugins_busy(None);
            host.show_plugins(port.rows());
            match done {
                Ok(said) => {
                    host.said(said, false);
                    // What is on disk is not what the agent is running until the
                    // graph is built again.
                    if let Some(control) = control {
                        if let Err(error) = control
                            .call(atomcode_host_api::HostCommand::Reload { session: root })
                            .await
                        {
                            // Not "installed, but…": the line above already
                            // said what happened, and this one runs after an
                            // uninstall and a marketplace change too.
                            host.said(
                                t(Msg::ReloadFailedAfterPlugin {
                                    why: &crate::commands::refusal(error),
                                })
                                .into_owned(),
                                true,
                            );
                        }
                    }
                }
                Err(why) => host.said(why, true),
            }
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
    }

    /// Ask the host what the Status page shows, and repaint when it answers
    /// (`crate::settings::gather_status`, which `/status` asks through too).
    fn fetch_status(&self) {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return;
        };
        let Some(control) = self.client.control() else {
            return;
        };
        let session = self.client.session();
        let described = self.client.described();
        let host = self.host.clone();
        let repaint = ctx.service::<RepaintSvc>();
        tokio::spawn(async move {
            let title = host.moment.read().expect("moment poisoned").title.clone();
            let page = crate::settings::gather_status(control, session, described, title).await;
            host.moment.write().expect("moment poisoned").status = Some(page);
            if let Some(repaint) = repaint {
                repaint.now();
            }
        });
    }

    /// Bring in what was typed into this project's other sessions, once.
    ///
    /// **Older than everything this session has**, so it goes in front: the
    /// arrow keys walk back in time, and a line from yesterday must not sit
    /// between two from this afternoon.
    ///
    /// Asked once per screen, and only when somebody actually reaches for the
    /// history — the answer is a walk over the project's session logs, and
    /// spending it on a person who never presses Up is spending it for nothing.
    /// One key while the reverse search is up. `true` to quit.
    ///
    /// The `Left` arm is the reason this is a function and not a match arm: a
    /// key the search does not answer for has to run the ordinary way, and the
    /// ordinary way is two lines that already exist at the bottom of the key
    /// routing. Duplicated here rather than restructured, because a match arm
    /// cannot fall through to the next one.
    fn run_search_key(&self, press: crate::surface::KeyPress, client: &AgentClient) -> bool {
        let step = {
            let mut m = self.host.moment.write().expect("moment poisoned");
            crate::search::key(&mut m, press)
        };
        // Every key the search takes changes the field (the query, or the
        // entry it accepted, or the draft Esc gave back), and the menu is read
        // off the field: a search that closed onto `/model` is a line with a
        // menu again.
        self.refresh_menu();
        match step {
            crate::search::Step::Took => false,
            crate::search::Step::Left => match self.keys.resolve(press) {
                Some(action) => self.act(action, client),
                None => false,
            },
        }
    }

    fn ask_for_older_history(&self) {
        {
            let mut asked = self.history_asked.lock().expect("history poisoned");
            if *asked {
                return;
            }
            *asked = true;
        }
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return;
        };
        let Some(control) = self.client.control() else {
            return;
        };
        let session = self.client.session();
        let host = self.host.clone();
        let repaint = ctx.service::<RepaintSvc>();
        tokio::spawn(async move {
            let entries = match control
                .call(HostCommand::History {
                    session,
                    limit: HISTORY_MOST,
                })
                .await
            {
                Ok(HostReply::History { entries }) => entries,
                _ => return,
            };
            if entries.is_empty() {
                return;
            }
            let mut m = host.moment.write().expect("moment poisoned");
            // `entries` is newest-first; the history is oldest-first.
            let older: Vec<String> = entries.into_iter().rev().collect();
            if !m.history_grew_older(older) {
                return;
            }
            drop(m);
            if let Some(repaint) = repaint {
                repaint.now();
            }
        });
    }

    /// How long the loop may sleep before it draws again by itself: a frame while
    /// something moves, until a notice runs out, or [`IDLE_LOOK`].
    fn next_look(&self) -> std::time::Duration {
        let m = self.host.moment.read().expect("moment poisoned");
        let notice = m
            .notice
            .as_ref()
            .filter(|notice| notice.is_live(m.now))
            .map(|notice| std::time::Duration::from_millis(notice.until.0.saturating_sub(m.now.0)));
        [
            self.host.modules.tick(&m),
            self.host.overlays.current().and_then(|up| up.tick()),
            notice,
        ]
        .into_iter()
        .flatten()
        .fold(IDLE_LOOK, std::time::Duration::min)
    }

    /// The idle beat: the account may have refreshed mid-window while nobody
    /// was looking. Re-ask — still throttled by [`ALLOWANCE_EVERY`] — only
    /// while a figure is actually on the row: the badge, by the SAME
    /// visibility the draw uses, or the `quota` field a person chose to keep
    /// up. A figure nobody sees costs a round trip for nothing.
    fn idle_beat(&self) {
        let badge_on_row = {
            let m = self.host.moment.read().expect("moment poisoned");
            let badge = m
                .allowance
                .as_ref()
                .is_some_and(|left| crate::modules::status::badge_visible(left, m.now));
            badge || (m.footer.shows(crate::footer::Field::Quota) && !m.quota.is_empty())
        };
        if badge_on_row && self.allowance_asks_out.load(Ordering::SeqCst) == 0 {
            // The idle ask is the ask itself: it rides the current generation
            // (see check_allowance), so a slow reply still lands. While any
            // ask is out the beat holds off — a second of the same
            // generation would be its out-of-order twin.
            self.check_allowance(false, true);
        }
        // And the Usage page, when somebody is on it: its figures are the same
        // server-side clock, and a page that sat there while a window turned
        // over would still draw the window that has already reset. Throttled
        // by the same ALLOWANCE_EVERY, so the badge and the page do not each
        // ask every beat.
        self.refresh_usage_if_visible();
    }

    fn check_allowance(&self, model_completed: bool, idle: bool) {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return;
        };
        let Some(control) = self.client.control() else {
            return;
        };
        let recheck_full_window = model_completed
            && self
                .host
                .moment
                .read()
                .expect("moment poisoned")
                .allowance
                .as_ref()
                .is_some_and(|window| window.percent >= 100);
        let generation = {
            let now = tokio::time::Instant::now();
            let mut last = self.allowance_checked.lock().expect("allowance poisoned");
            if last.is_some_and(|(at, rechecked)| {
                now.duration_since(at) < ALLOWANCE_EVERY && (!recheck_full_window || rechecked)
            }) {
                return;
            }
            // A successful model turn can be the first sign of an early reset.
            // Allow one immediate recheck, even if the old lookup is in flight.
            *last = Some((now, recheck_full_window));
            // An idle re-ask rides the CURRENT generation instead of bumping
            // it: consecutive idle asks sit ALLOWANCE_EVERY apart, and a reply
            // slower than that would be retired by the next ask's bump — the
            // badge would never follow a mid-window refresh. Turn-end and
            // model-switch asks supersede what is in flight, as before.
            if idle {
                self.allowance_generation.load(Ordering::SeqCst)
            } else {
                self.allowance_generation.fetch_add(1, Ordering::SeqCst) + 1
            }
        };
        // Count every ask in flight: an idle ask rides the CURRENT
        // generation, so a second ask of that same generation — the beat
        // racing a turn-end ask — could land out of order. The count clears
        // when the ask's task ends — landed, failed, stale or superseded.
        self.allowance_asks_out.fetch_add(1, Ordering::SeqCst);
        let ask_out = self.allowance_asks_out.clone();
        let session = self.client.session();
        let host = self.host.clone();
        let nudged = self.allowance_nudged.clone();
        let client = self.client.clone();
        let allowance_generation = self.allowance_generation.clone();
        let failed_generation = self.failed_generation.clone();
        let allowance_figures_generation = self.allowance_figures_generation.clone();
        let addressed_session = session.clone();
        let repaint = ctx.service::<RepaintSvc>();
        tokio::spawn(async move {
            let _ask_done = AskDone(ask_out);
            // The cheap form — the windows and nothing else. The plan behind
            // them and what has been spent are two more round trips, and
            // neither is on this row.
            let windows = match tokio::time::timeout(
                ALLOWANCE_HOST_TIMEOUT,
                control.call(HostCommand::Usage {
                    session,
                    windows_only: true,
                }),
            )
            .await
            {
                Ok(Ok(HostReply::Usage {
                    windows,
                    unavailable: None,
                    ..
                })) => windows,
                // A host that will not say leaves the row as it was. Blanking
                // it on a failed question would read as "you are back to zero"
                // — but the failure is remembered while it is still the
                // newest ask: the run of failed asks grows at its oldest end,
                // so the reply from just before the run is the freshest
                // figure in hand and may land. A superseded ask's late
                // failure must not clobber the run's record.
                _ => {
                    // This ask was the newest when the failure arrived (the
                    // generation check above), so it starts — or extends —
                    // the run of failed asks. A superseded ask's late failure
                    // never gets here, which is what keeps the run's record
                    // from being clobbered.
                    if generation == allowance_generation.load(Ordering::SeqCst) {
                        let previous = failed_generation.load(Ordering::SeqCst);
                        if previous == 0 {
                            failed_generation.store(generation, Ordering::SeqCst);
                        }
                    }
                    return;
                }
            };
            // Out of quota: the alternative is a command most people do not know
            // exists, and the other front end says the same thing on the same
            // condition (`atomcode-tuix`'s `openrouter_connect::quota_exhausted`).
            // Once per screen — the account stays out until the window turns
            // over, and the row keeps carrying the figure meanwhile.
            if client.session() != addressed_session {
                return;
            }
            let (changed, warning) = {
                let mut m = host.moment.write().expect("moment poisoned");
                let current = allowance_generation.load(Ordering::SeqCst);
                let failed = failed_generation.load(Ordering::SeqCst);
                let figures = allowance_figures_generation.load(Ordering::SeqCst);
                // The pre-failure exemption covers only a reply newer than
                // the recorded mark: standing figures after a landing, or the
                // switch's own generation after a model switch — a reply
                // older than THAT is about the previous provider.
                let retired = generation != current
                    && !(failed != 0 && generation < failed && generation >= figures);
                if retired {
                    return;
                }
                // Fresh data in hand: the run of failed asks it outlived is over.
                failed_generation.store(0, Ordering::SeqCst);
                allowance_figures_generation.store(generation, Ordering::SeqCst);
                let warning = crate::moment::Allowance::exhausted(&windows)
                    .filter(|_| !nudged.swap(true, Ordering::SeqCst))
                    .map(|spent| {
                        t(Msg::AllowanceExhaustedOpenRouter {
                            label: &spent.label,
                        })
                        .into_owned()
                    });
                let nearest = crate::moment::Allowance::nearest(&windows, m.now);
                let quota = crate::moment::Allowance::all(&windows, m.now);
                let changed = m.allowance != nearest || m.quota != quota;
                m.allowance = nearest;
                m.quota = quota;
                (changed, warning)
            };
            let said = warning.is_some();
            if let Some(warning) = warning {
                host.say(warning, false);
            }
            if changed || said {
                if let Some(repaint) = repaint {
                    repaint.now();
                }
            }
        });
    }

    /// Ask the host what the Usage page shows, and repaint when it answers.
    ///
    /// Asked rather than waited for: an allowance window moves on the server's
    /// clock, so there is nothing to subscribe to — it is fetched when the page
    /// is opened, when somebody moves onto it, and again at the end of a turn
    /// while it is the page on screen (see [`Self::usage_page_visible`]). On its
    /// own task because both questions are round trips and a screen that blocked
    /// on them would stop painting; the repaint seam is how the answer gets
    /// drawn, since nothing about it came from a keystroke.
    fn fetch_usage(&self) {
        self.ask_usage(true);
    }

    /// The beat's re-ask of a page nobody has just asked for.
    ///
    /// It rides the current generation instead of bumping it, for the reason the
    /// badge's idle beat does (`check_allowance`): consecutive re-asks sit
    /// [`ALLOWANCE_EVERY`] apart, so a reply slower than that would be retired by
    /// the next re-ask's bump and a slow host's page would never follow the turns
    /// it exists to follow. Nothing else is out when it goes (see
    /// [`Self::refresh_usage_if_visible`]), so riding cannot be drawn out of
    /// order with a twin either.
    fn reask_usage(&self) {
        self.ask_usage(false);
    }

    /// **`supersede`** decides who retires whom: somebody asking for the page
    /// retires whatever is in flight, while the beat's own re-ask rides it.
    fn ask_usage(&self, supersede: bool) {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return;
        };
        let Some(control) = self.client.control() else {
            return;
        };
        let session = self.client.session();
        // Newest ask wins, for the asks a person made. The page draws one
        // session's figures, and a reply that a later ask (or a session switch)
        // has already superseded would draw the previous ones over them.
        let generation = if supersede {
            self.usage_generation.fetch_add(1, Ordering::SeqCst) + 1
        } else {
            self.usage_generation.load(Ordering::SeqCst)
        };
        *self.usage_checked.lock().expect("usage poisoned") = Some(tokio::time::Instant::now());
        self.usage_asks_out.fetch_add(1, Ordering::SeqCst);
        let ask_out = self.usage_asks_out.clone();
        let host = self.host.clone();
        let client = self.client.clone();
        let usage_generation = self.usage_generation.clone();
        let addressed = session.clone();
        let repaint = ctx.service::<RepaintSvc>();
        tokio::spawn(async move {
            let _ask_done = AskDone(ask_out);
            // One budget for the pair: a host that answers neither question
            // leaves the page as it was rather than blanking figures somebody
            // is reading — and a host slow enough that the pair overruns the
            // deadline leaves the same page, still as it was.
            let answered = tokio::time::timeout(ALLOWANCE_HOST_TIMEOUT, async {
                let context = match control
                    .call(HostCommand::Context {
                        session: session.clone(),
                        prompt: false,
                    })
                    .await
                {
                    Ok(HostReply::Context {
                        window,
                        used,
                        model,
                        ..
                    }) if window > 0 => Some(crate::settings::ContextUse {
                        model,
                        used,
                        window,
                    }),
                    _ => None,
                };
                let (windows, plan, stats, unavailable, stats_unavailable) = match control
                    .call(HostCommand::Usage {
                        session,
                        windows_only: false,
                    })
                    .await
                {
                    Ok(HostReply::Usage {
                        windows,
                        plan,
                        stats,
                        unavailable,
                        stats_unavailable,
                    }) => (windows, plan, stats, unavailable, stats_unavailable),
                    // The host itself would not answer. That is not "nothing to
                    // count" either — the page says which it was rather than
                    // drawing an empty allowance over a live one, on both tabs.
                    Ok(other) => {
                        let why = Some(format!("{other:?}"));
                        (Vec::new(), None, None, why.clone(), why)
                    }
                    Err(error) => {
                        let why = Some(format!("{error:?}"));
                        (Vec::new(), None, None, why.clone(), why)
                    }
                };
                (
                    context,
                    windows,
                    plan,
                    stats,
                    unavailable,
                    stats_unavailable,
                )
            })
            .await;
            let Ok((context, windows, plan, stats, unavailable, stats_unavailable)) = answered
            else {
                return;
            };
            if usage_generation.load(Ordering::SeqCst) != generation
                || client.session() != addressed
            {
                return;
            }
            host.moment.write().expect("moment poisoned").usage =
                Some(crate::settings::UsagePage {
                    context,
                    windows,
                    plan,
                    stats,
                    unavailable,
                    stats_unavailable,
                });
            if let Some(repaint) = repaint {
                repaint.now();
            }
        });
    }

    /// Is somebody looking at the page whose figures come from the host?
    ///
    /// The same visibility the draw uses, for the same reason the badge's idle
    /// beat reads it: the panel is up **and** it is on the Usage tab. A figure
    /// nobody is on costs a round trip for nothing.
    fn usage_page_visible(&self) -> bool {
        let m = self.host.moment.read().expect("moment poisoned");
        m.settings_panel
            .as_ref()
            .is_some_and(|panel| panel.tab == crate::settings::Tab::Usage)
    }

    /// Re-ask what the Usage page shows, while somebody is on that page.
    ///
    /// A turn ending is the moment the figures on it moved, and the page was
    /// the one thing the turn did not tell anybody about — it drew whatever was
    /// fetched when it was opened until it was opened again. Throttled by
    /// [`ALLOWANCE_EVERY`] like the badge's own re-ask: the same figures come
    /// back inside half a minute, and a run of turns is one question rather
    /// than one per turn. One at a time too: an ask still out holds the next
    /// one back rather than being retired by it, which is what keeps a slow
    /// host's answer from being thrown away every interval. The open and
    /// tab-switch paths are not throttled — there somebody asked for the page,
    /// which is a different moment.
    fn refresh_usage_if_visible(&self) {
        if !self.usage_page_visible() {
            return;
        }
        // One ask at a time, like the badge's beat: a second one launched while
        // the first is still out would ride the same generation, and its twin
        // could land out of order. On a slow host it is worse than that — every
        // re-ask would retire the reply the previous one is still carrying, and
        // the page would never follow a turn at all.
        if self.usage_asks_out.load(Ordering::SeqCst) != 0 {
            return;
        }
        {
            let now = tokio::time::Instant::now();
            let mut last = self.usage_checked.lock().expect("usage poisoned");
            if last.is_some_and(|at| now.duration_since(at) < ALLOWANCE_EVERY) {
                return;
            }
            *last = Some(now);
        }
        self.reask_usage();
    }

    /// Bring the Usage page's figures in when somebody just moved onto it.
    ///
    /// The page is left alone while it is off screen, so a person arriving from
    /// another tab is owed an answer — unthrottled, because they asked for the
    /// page rather than it merely being up.
    fn entered_usage_tab(&self, was: Option<crate::settings::Tab>) {
        if was != Some(crate::settings::Tab::Usage) && self.usage_page_visible() {
            self.fetch_usage();
        }
    }

    /// Run one key against the settings panel, and act on what it asked for.
    ///
    /// One implementation for two callers, which is the point: the keyboard path
    /// and a click both end up here. A pointer press that reached a setting has
    /// the row armed and then runs *this* with a return, rather than a second
    /// copy of "confirm the pointed row" that would agree with the keyboard
    /// until one of them was changed.
    ///
    /// **True when a frame is owed.**
    fn run_settings_key(&self, press: crate::surface::KeyPress) -> bool {
        // Which page the panel was on, before the key had its way: a person
        // moving onto the Usage tab asked for the figures on it, and the page
        // was left alone while it was off screen.
        let was_on = self
            .host
            .moment
            .read()
            .expect("moment poisoned")
            .settings_panel
            .as_ref()
            .map(|panel| panel.tab);
        let (changed, asked) = self.host.settings_key(press);
        self.entered_usage_tab(was_on);
        if let Some(step) = asked {
            let done = match &step {
                crate::settings::Step::Set { id, value } => self.apply_setting(id, value),
                // Unsetting goes over the same seam and through the same
                // reload: what the running graph has to be told is that the
                // configuration changed, not which way.
                crate::settings::Step::Reset { id } => self.reset_setting(id),
                _ => Ok(()),
            };
            match done {
                Ok(()) => {
                    self.refresh_settings();
                    // The field list is done once it is saved; the colour list
                    // stays up, since a person colours several in a row.
                    if matches!(&step, crate::settings::Step::Set { id, .. } | crate::settings::Step::Reset { id } if id == crate::settings::FOOTER_SEGMENTS)
                    {
                        if let Some(panel) = self
                            .host
                            .moment
                            .write()
                            .expect("moment poisoned")
                            .settings_panel
                            .as_mut()
                        {
                            panel.footer = None;
                        }
                    }
                    if matches!(&step, crate::settings::Step::Set { id, .. } | crate::settings::Step::Reset { id } if id == crate::settings::NEWLINE_KEYS)
                    {
                        if let Some(panel) = self
                            .host
                            .moment
                            .write()
                            .expect("moment poisoned")
                            .settings_panel
                            .as_mut()
                        {
                            let value = match &step {
                                crate::settings::Step::Set { value, .. } => value.as_str(),
                                _ => "default",
                            };
                            panel.keybindings =
                                Some(crate::settings::KeybindingEditor::opening(value));
                        }
                    }
                }
                Err(why) => {
                    let mut moment = self.host.moment.write().expect("moment poisoned");
                    if let Some(editor) = moment
                        .settings_panel
                        .as_mut()
                        .and_then(|panel| panel.footer.as_mut())
                    {
                        editor.refused(why);
                    } else if let Some(editor) = moment
                        .settings_panel
                        .as_mut()
                        .and_then(|panel| panel.keybindings.as_mut())
                    {
                        editor.error = Some(why);
                    } else {
                        drop(moment);
                        self.host.say(&why, true);
                    }
                }
            }
            return true;
        }
        changed
    }

    /// Send one change over the settings seam, then tell the runtime about it.
    ///
    /// `Err` is the launcher's refusal, verbatim: a value the product will not
    /// take, or a file it cannot write. This end does not second-guess it — the
    /// screen has no idea what the configuration accepts, which is the whole
    /// reason the port exists.
    ///
    /// **Writing the file is not making it so.** A setting that says `Reload` or
    /// `Reprepare` is one the running graph has to be told about, and the only
    /// way to tell it is `HostCommand::Reload` — which reads the configuration
    /// again and rebuilds what changed (`atomcode-coding/src/front_end.rs`).
    /// The distinction is the row's `applies`, not a list of ids here: a setting
    /// whose policy is `Restart` is one a reload would not reach anyway, so
    /// asking is skipped rather than answered with a lie.
    fn apply_setting(&self, id: &str, value: &str) -> Result<(), String> {
        if id == crate::settings::QUESTION_EDIT_KEY {
            crate::keymap::parse_question_edit_key(value)?;
        }
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return Err(t(Msg::ScreenNotConnectedSettings).into_owned());
        };
        let Some(port) = ctx.service::<crate::plugin::SettingsSvc>() else {
            return Err(t(Msg::NoSettingsPort).into_owned());
        };
        if id == crate::settings::NEWLINE_KEYS {
            let keys = crate::keymap::parse_newline_bindings(value)?;
            self.keys
                .configure_newline(keys, || port.set(id, value).map(|_| ()))?;
        } else {
            port.set(id, value)?;
        }
        self.reload_if_a_change_needs_it(id)
    }

    /// The same, for putting one back to the build's own answer.
    ///
    /// Everything after the write is identical, which is why it is the same
    /// call: what the running graph has to be told is that the configuration
    /// changed, and it reads the file again either way.
    fn reset_setting(&self, id: &str) -> Result<(), String> {
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return Err(t(Msg::ScreenNotConnectedSettings).into_owned());
        };
        let Some(port) = ctx.service::<crate::plugin::SettingsSvc>() else {
            return Err(t(Msg::NoSettingsPort).into_owned());
        };
        if id == crate::settings::NEWLINE_KEYS {
            self.keys
                .configure_newline(None, || port.reset(id).map(|_| ()))?;
        } else {
            port.reset(id)?;
        }
        self.reload_if_a_change_needs_it(id)
    }

    /// Hand the runtime a reload, when the setting that changed is one it can
    /// act on.
    ///
    /// Fire and forget, on its own task, for the reason every other host command
    /// is: a reload rebuilds the graph and a screen that blocked on it would
    /// stop painting while it did. A failure is said out loud rather than
    /// swallowed — "the file changed but the session did not" is exactly the
    /// state a person must not be left in silently.
    fn reload_if_a_change_needs_it(&self, id: &str) -> Result<(), String> {
        // The language row is `ImmediateUi`: there is nothing for the graph to
        // do, but the catalog rows' glosses live in a description this screen
        // already holds, so it is asked for again. Host control does the same
        // for its own writers (`crate::host`, `RuntimeControl::redescribe`).
        if id == "language" {
            self.client.refresh_descriptions();
        }
        let needs = {
            let m = self.host.moment.read().expect("moment poisoned");
            m.settings
                .rows()
                .iter()
                .find(|row| row.id == id)
                .map(|row| {
                    matches!(
                        row.applies,
                        crate::settings::Applies::Reload | crate::settings::Applies::Reprepare
                    )
                })
                .unwrap_or(false)
        };
        if !needs {
            return Ok(());
        }
        let Some(control) = self.client.control() else {
            return Ok(());
        };
        let root = self.client.root();
        // The host itself, not a wake: the loop owns the wake channel, and a
        // command's failure has to reach the tip row from a task that is not the
        // loop. `Host::say` is the one way to say something on the screen, and
        // it wakes the loop for the frame it lands in.
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let outcome = control
                .call(atomcode_host_api::HostCommand::Reload { session: root })
                .await;
            if let Err(error) = outcome {
                // Rendered by the same function the commands use, so one host
                // error reads the same wherever it surfaces.
                host.say(
                    t(Msg::SettingWrittenReloadFailed {
                        why: &crate::commands::refusal(error),
                    })
                    .into_owned(),
                    true,
                );
                if let Some(keys) = keys {
                    let _ = keys.send(Wake::Fact);
                }
            }
        });
        Ok(())
    }

    fn refresh_members(&self) {
        let members = self.members.moment_members();
        let mut moment = self.host.moment.write().expect("moment poisoned");
        if moment.members != members {
            moment.members = members;
        }
    }

    /// Whether the team panel is drawn with rows to switch between: then the
    /// pointer is followed, for the row under it to light.
    fn team_on_screen(&self) -> bool {
        self.host.modules.has_view(crate::modules::team::ID)
            && !crate::modules::team::targets(&self.host.moment.read().expect("moment poisoned"))
                .is_empty()
    }

    /// Put `session` — the lead or a member — on screen (`docs/adr/0023` §3):
    /// the screen emptied and drawn again from what is known of it, the input
    /// and the stream now its. `false` when it was already there.
    fn look_at(&self, session: &str) -> bool {
        let Some(known) = self.client.look_at(session) else {
            return false;
        };
        // What a stop in progress is taking back comes back now: the turn end
        // that would settle it belongs to the view being left, and this screen
        // will not see it.
        let stopped = self.host.take_stopped();
        self.host.switch_view();
        self.hand_back(stopped);
        let seed = self
            .client
            .view
            .lock()
            .expect("client poisoned")
            .sessions
            .get(session)
            .map(|view| view.history_seed.clone())
            .unwrap_or_default();
        self.host.seed_history(&seed);
        let through = seed.last().map_or(0, |e| e.seq);
        for logged in known.iter().filter(|e| e.seq > through) {
            self.host.absorb_logged(logged);
        }
        self.mark_undone();
        // `switch_view` left the line at Idle; what the session last said puts
        // it back. The lead too, not only the members the roster knows: its
        // turn events are dropped while a member is on screen, so coming back
        // to a lead that is still working found it "idle" — and esc, reading
        // that, armed a double-tap instead of stopping the turn.
        let activity = match self.client.status_of(session) {
            Some(AgentStatus::Working) => Some(crate::moment::Activity::Working),
            Some(AgentStatus::Stopping) => Some(crate::moment::Activity::Stopping),
            _ if self.members.is_working(session) => Some(crate::moment::Activity::Working),
            _ => None,
        };
        let member_cwd = self.client.member_cwd();
        let mut m = self.host.moment.write().expect("moment poisoned");
        m.viewing = session.to_string();
        m.member_cwd = member_cwd;
        if let Some(activity) = activity {
            m.activity = activity;
        }
        // Back on a lead that is still working, its turn end is still to come
        // — the start was dropped while a member was on screen, not undone.
        m.turn_open = session == self.client.root() && activity.is_some();
        drop(m);
        // A goal of this session's that ended while another was on screen.
        flush_held_goal_end(&self.host);
        true
    }

    /// Tell the screen which turns were taken back, from the facts it has —
    /// and which of them a *rewind* took, which is drawn differently.
    /// Take a stopped prompt back out of the conversation, once it is known
    /// the model had not answered it (see [`crate::moment::Retract`]).
    ///
    /// Through `HostCommand::Undo`, the same road `/undo` takes: a `Rewound`
    /// fact is appended, the log is not rewritten (`docs/adr/0024` §17), and the
    /// screen stops drawing the turn when that fact folds in. The words are in
    /// the composer already, so the undo's own hand-back is not used. A refusal
    /// (the log moved on, the runtime was busy) leaves the turn as it was — what
    /// happened before this existed.
    fn try_retract(&self) {
        let pending = {
            let m = self.host.moment.read().expect("moment poisoned");
            match &m.retract {
                Some(retract) if retract.ended => retract.clone(),
                _ => return,
            }
        };
        // The log has not ended a stopped turn yet — or the stop took the words
        // before a turn opened them, and there is none to end. Either way,
        // nothing to decide; a next send or a switch drops the pending one.
        let Some(turn) = pending.turn else {
            return;
        };
        let root = self.client.root();
        let decision = if self.client.session() == root {
            // Borrowed, not copied: the conversation can be megabytes and this
            // runs while a turn is ending.
            self.client
                .with_events(|events| retract_decision(events, turn, &pending.text))
        } else {
            // A screen on a member: nothing of the lead's to take back.
            RetractDecision::Keep
        };
        let turn = match decision {
            RetractDecision::Wait => return,
            RetractDecision::Keep => None,
            RetractDecision::Take(turn) => Some(turn),
        };
        self.host.moment.write().expect("moment poisoned").retract = None;
        let (Some(turn), Some(control)) = (turn, self.client.control()) else {
            return;
        };
        let based_on = self.client.root_high();
        let epoch = self.host.screen_epoch();
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            let undone = control
                .call(HostCommand::Undo {
                    session: root,
                    turn: Some(turn),
                    based_on,
                })
                .await;
            // Only once it is really gone is there nothing to say was stopped:
            // the screen is then as it was before the words were sent, with the
            // words in the field. A refused undo leaves the turn standing, and
            // the `已中断` note stays with it — cleared early, a turn the model
            // still has sat above the same words in the composer with nothing
            // saying so, one Enter from asking it twice.
            if matches!(undone, Ok(atomcode_host_api::HostReply::Undone { .. }))
                && host.took_back(epoch)
            {
                if let Some(keys) = keys {
                    let _ = keys.send(Wake::Fact);
                }
            }
        });
    }

    fn mark_undone(&self) -> bool {
        // Borrowed, not copied: this runs on every turn that was taken back,
        // and the conversation it reads can be megabytes.
        let (undone, rewound) = self.client.with_events(|events| {
            (
                atomcode_kernel::session::undone_turns(events),
                atomcode_kernel::session::rewound_turns(events),
            )
        });
        self.host.mark_undone(undone, rewound)
    }

    /// A key while the team panel has the keyboard: move, switch, or give it back.
    fn team_key(&self, press: crate::surface::KeyPress) -> bool {
        use crate::surface::{Key, Mods};
        match (press.key, press.mods) {
            // ↑ off the first row goes back up to the composer — the way ↓
            // came down into the panel.
            (Key::Up, _) | (Key::Char('k'), Mods::CTRL) => {
                if !self.host.move_team_by(-1) {
                    self.host.unfocus_team();
                }
            }
            (Key::Down, _) | (Key::Char('j'), Mods::CTRL) => {
                self.host.move_team_by(1);
            }
            (Key::Enter, _) => {
                if let Some(session) = self.host.team_target() {
                    self.take_team_target(&session);
                }
                self.host.unfocus_team();
            }
            (Key::Esc, _) | (Key::Tab, _) | (Key::BackTab, _) => {
                self.host.unfocus_team();
            }
            _ => {}
        }
        false
    }

    /// Offer an open item on a live completion while the model suggestion is pending.
    fn offer_current_todo(&self) -> bool {
        use atomcode_capabilities::tools::todo::TodoStatus;

        {
            let m = self.host.moment.read().expect("moment poisoned");
            // Work this conversation started is still running: the turn ended to
            // wait for it, and its result starts the next turn on its own (the
            // live line says `等待 N 个…完成`). Telling the person to continue
            // would have them restart what is already coming.
            if m.suggestion.is_some()
                || !m.input.is_empty()
                || m.secret.is_some()
                || m.autonomy.is_some()
                || m.working_members() > 0
                || m.bg.working_for(&m.lead) > 0
            {
                return false;
            }
        }

        let (session, items) = {
            let views = self.client.view.lock().expect("client poisoned");
            let Some(screen) = views.screen() else {
                return false;
            };
            if !screen.outstanding.is_empty() {
                return false;
            }
            (
                views.on_screen.clone(),
                crate::modules::todo::plan_items(&screen.events),
            )
        };
        let next = items
            .iter()
            .find(|item| item.status == TodoStatus::InProgress)
            .or_else(|| items.iter().find(|item| item.status == TodoStatus::Pending));
        if let Some(next) = next {
            let title = crate::text::one_line(&next.content);
            if !title.is_empty() {
                let text = t_verbatim(Msg::ComposerContinueTodo { title: &title });
                return took_suggestion(&self.host.moment, &session, &text);
            }
        }
        false
    }

    /// Ask for a `※ recap:` under the turn that just ended, when it is one a
    /// person needs help coming back to — see [`wants_recap`]. In the
    /// background: the side call takes seconds, and the screen paints on. What
    /// comes back after a new turn or a switch is dropped (`recaps`), and a
    /// recap that cannot be had is no line at all.
    fn maybe_recap(&self) {
        let began = self.turn_began.lock().expect("turn poisoned").take();
        let away = self.away_this_turn.swap(false, Ordering::SeqCst);
        let (w, h) = self.surface.size();
        let rows = reply_rows(&self.last_reply.lock().expect("reply poisoned"), w);
        let (on, autonomous) = {
            let m = self.host.moment.read().expect("moment poisoned");
            (m.recap_on(), m.autonomy.is_some())
        };
        // A goal or a loop runs turn after turn on its own: a recap of each
        // would be a paid side call per round, nearly all of them never read.
        if !on || autonomous || self.client.session() != self.client.root() {
            return;
        }
        if !wants_recap(began.map(|b| b.elapsed()), away, rows, h) {
            return;
        }
        let Some(control) = self.client.control() else {
            return;
        };
        let session = self.client.root();
        let host = self.host.clone();
        let keys = self.wake.lock().expect("wake poisoned").clone();
        let recaps = self.recaps.clone();
        let ticket = recaps.load(Ordering::SeqCst);
        let task = tokio::spawn(async move {
            let Ok(HostReply::Recap { text: Some(text) }) =
                control.call(HostCommand::Recap { session }).await
            else {
                return;
            };
            if recaps.load(Ordering::SeqCst) != ticket {
                return;
            }
            host.show_recap(text);
            if let Some(keys) = keys {
                let _ = keys.send(Wake::Fact);
            }
        });
        *self.recap_task.lock().expect("recap poisoned") = Some(task);
    }

    /// A recap on its way is no longer wanted — a new turn, a new prompt, a
    /// different conversation on screen: it is dropped if it comes back, and
    /// the side call is stopped so it is not paid for either.
    fn drop_recap(&self) {
        self.recaps.fetch_add(1, Ordering::SeqCst);
        if let Some(task) = self.recap_task.lock().expect("recap poisoned").take() {
            task.abort();
        }
    }

    /// What a press on a team panel row does: an agent is switched to; a
    /// background session — which is not this session's to draw — opens the
    /// `/bg` panel at it, where it can be opened, answered or dropped.
    fn take_team_target(&self, session: &str) {
        if self.host.team_target_is_return(session) {
            self.foreground_background(session);
        } else if self.host.team_target_is_background(session) {
            self.host.open_bg_at(session);
        } else {
            self.switch_to(session);
        }
    }

    /// A late refusal must not clear a newer switch or its breadcrumb.
    fn finish_background_switch(&self, request: u64, target: &str) -> bool {
        if self
            .background_switching
            .compare_exchange(request, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        let mut pending = self
            .pending_background_switch
            .lock()
            .expect("background switch poisoned");
        if pending.as_ref().is_some_and(|p| p.target == target) {
            *pending = None;
        }
        true
    }

    /// Select an existing live runtime without replacing or cancelling its turn.
    fn foreground_background(&self, target: &str) {
        let request = self
            .background_switch_requests
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        if self
            .background_switching
            .compare_exchange(0, request, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        if let Some(keys) = self.wake.lock().expect("wake poisoned").clone() {
            let _ = keys.send(Wake::Foreground {
                request,
                session: self.client.root(),
                target: target.to_owned(),
            });
        } else {
            self.background_switching.store(0, Ordering::SeqCst);
        }
    }

    /// Switch the screen, and say where it went.
    fn switch_to(&self, session: &str) {
        // A recap on its way was about the conversation that was on screen.
        self.drop_recap();
        if self.look_at(session) {
            // A subagent by what it was asked to do: its id is minted.
            let name = if session == self.client.root() {
                t(Msg::TeamLead).into_owned()
            } else {
                self.members
                    .label_of(session)
                    .unwrap_or_else(|| session.rsplit('/').next().unwrap_or(session).to_string())
            };
            self.host
                .say(t(Msg::NowViewing { name: &name }).into_owned(), false);
        }
    }

    /// A question from the agent, put on the screen and answered back.
    ///
    /// The question drawn is the one the agent wrote into the log just before
    /// asking, when it is there — options, asker and call exactly as recorded —
    /// and one read off the request otherwise. The answer goes back under the
    /// request's id, in the request's own terms.
    fn ask(&self, id: RequestId, kind: &str, payload: Value) {
        // A batch: several questions in one request
        // (`{"questions": [...]}` → `{"responses": [...]}`). Asked one at a
        // time, because a person answers one thing at a time, and answered as
        // one reply because that is what the asking tool waits for.
        //
        // Without this the screen could not parse the payload at all and
        // answered `Null` — which the tool reads as "no driver can present
        // this" and tells the model **interactive questions are not supported
        // in this environment**. A screen that is sitting right there, with a
        // question panel, saying it cannot ask.
        // One look at the log, borrowed: the screen's facts and the lead's are
        // the same conversation whenever the screen shows the lead (the
        // ordinary case), and copying them apart meant copying the same
        // megabytes twice on every question.
        // The batch case is the cheap one to rule out: `batch_for` reads the
        // screen's facts. `call_asking` walks the whole log, so it is computed
        // only once a question was actually found — computing it here as well
        // made every non-batch question (an approval, an ordinary question) scan
        // the log twice, and the log is the thing this whole change is about
        // not reading twice.
        // One look, both halves: the question is read from the screen's facts
        // and the call from the lead's, and both are read **under one lock**.
        // Two looks took the lock twice and each threw half away — and the log
        // is the thing this whole change is about not reading twice.
        //
        // `call_asking` walks the whole log, so it is computed only once a
        // question was actually found — computing it alongside the question
        // made every approval and every ordinary question scan the log twice.
        let (questions, call) = self.client.with_screen_and_root_events(|screen, root| {
            let questions = crate::ask::batch_for(kind, &payload, screen);
            let call = questions
                .as_ref()
                .and_then(|_| crate::ask::call_asking(kind, &payload, root));
            (questions, call)
        });
        if let Some(questions) = questions {
            // Put together, answered together: one panel with a page per
            // question and a page to check them on, sent back as one reply.
            // A question left unanswered — declined, or skipped on the way
            // to the review page — is that question declined, not the batch.
            let n = questions.len();
            let (ask, answer) = self.host.asks.push_batch_with_id(questions);
            self.remember_ask(id, ask, &payload, call);
            let client = self.client.clone();
            tokio::spawn(async move {
                // Taken down — answered elsewhere, or its turn is over: nothing
                // to send. Withdrawing is not answering.
                let Ok(mut replies) = answer.await else {
                    return;
                };
                replies.resize(n, None);
                let answers: Vec<Value> = replies.into_iter().map(crate::ask::declinable).collect();
                client.respond(id, serde_json::json!({ "responses": answers }));
            });
            return;
        }
        // Borrowed, not copied: see the batch path above.
        //
        // One look, both halves — see the batch path for why.
        let (asked, call) = self.client.with_screen_and_root_events(|screen, root| {
            let asked = crate::ask::question_for(kind, &payload, screen);
            let call = asked
                .as_ref()
                .and_then(|_| crate::ask::call_asking(kind, &payload, root));
            (asked, call)
        });
        let Some(asked) = asked else {
            // Nothing this screen knows how to put to a person: refused, never
            // left hanging.
            self.client.respond(id, Value::Null);
            return;
        };
        let (ask, answer) = self.host.asks.push_with_id(asked);
        if kind == atomcode_capabilities::tools::APPROVAL_KIND
            && payload["request_scope"] == "session"
        {
            self.asks_ledger
                .lock()
                .expect("asks poisoned")
                .bind_request(id, ask);
        } else {
            self.remember_ask(id, ask, &payload, call);
        }
        let client = self.client.clone();
        let kind = kind.to_string();
        tokio::spawn(async move {
            // Taken down — answered elsewhere, or its turn is over: nothing to
            // send. Withdrawing is not answering.
            let Ok(chosen) = answer.await else {
                return;
            };
            client.respond(id, crate::ask::response_for(&kind, chosen));
        });
    }

    fn remember_ask(&self, id: RequestId, ask: u64, payload: &Value, call: Option<String>) {
        // The words of the (first) question: what pairs it with its `Asked`.
        let prompt = payload
            .get("question")
            .or_else(|| payload.pointer("/questions/0/question"))
            .and_then(Value::as_str);
        let mut ledger = self.asks_ledger.lock().expect("asks poisoned");
        ledger.shown(ask, prompt, call);
        ledger.bind_request(id, ask);
    }

    /// Take down the questions that stopped waiting without this screen
    /// answering them — `atomcode-tuix`'s `retract_stale_approval` and its
    /// turn-end clear, for every question rather than approvals alone.
    ///
    /// * The asking session's [`Answered`] fact: the asking row writes it when
    ///   the question closes, however it closed — answered here, answered on the
    ///   web page in sync, refused by its timeout, refused on a stop. The one
    ///   signal that comes from the owner of the question. Questions are asked
    ///   one at a time per session, so it closes that session's oldest one.
    /// * For a question asked with no `Asked` fact, the result of the call it
    ///   was asked from.
    /// * The lead's turn is over: none of its questions is waiting any more. A
    ///   member's question is left alone — its turn is its own, and taking it
    ///   down unanswered would leave the member waiting on nobody.
    ///
    /// `true` when a panel came down, which a frame has to show.
    ///
    /// [`Answered`]: atomcode_kernel::session::SessionEvent::Answered
    fn settle_asks(&self, event: &AgentEvent) -> bool {
        use atomcode_kernel::session::SessionEvent;
        let gone = {
            let mut ledger = self.asks_ledger.lock().expect("asks poisoned");
            match event {
                AgentEvent::RequestWithdrawn { id } => ledger.withdrawn(*id),
                AgentEvent::Fact(committed) => match &committed.event {
                    SessionEvent::Asked { question, .. } => {
                        ledger.asked(&committed.session, question);
                        Vec::new()
                    }
                    SessionEvent::Answered { by, .. } => {
                        ledger.answered(&committed.session, by, |ask| self.host.asks.is_up(ask))
                    }
                    SessionEvent::ToolResultLogged { call_id, .. } => ledger.call_settled(call_id),
                    _ => Vec::new(),
                },
                AgentEvent::TurnComplete { .. } | AgentEvent::Cancelled => {
                    ledger.turn_ended(&self.client.root())
                }
                _ => Vec::new(),
            }
        };
        let mut any = false;
        for ask in gone {
            any |= self.host.asks.withdraw(ask);
        }
        any
    }

    /// Put a policy intervention to the person, and act on what they pick.
    ///
    /// The ways out are the intervention's own — the kernel says which apply,
    /// and offering one it did not name would be offering something that will
    /// be refused. The choice is carried out by the `policy` command in the
    /// catalog (M5.5), which is where the two judgements about it live: whether
    /// anything is waiting, and whether this is one of its ways out
    /// (`docs/adr/0021` §8). The screen asks; the row decides.
    fn ask_about_policy(
        &self,
        intervention: atomcode_kernel::event::PolicyIntervention,
        instructions: Option<String>,
    ) {
        let mut views = self.client.view.lock().expect("client poisoned");
        let session = views.on_screen.clone();
        let view = views.sessions.entry(session).or_default();
        let previous = view.policy_panel.take();
        if let Some((_, panel)) = previous {
            self.host.asks.withdraw(panel);
        }
        let options = policy_options(&intervention);
        if options.is_empty() {
            // Nothing to offer is not a question. Say what happened instead, so
            // the turn ending has a reason on screen.
            drop(views);
            self.say(&t(Msg::PolicyBlockedNoWayOut));
            return;
        }
        let question = atomcode_harness::seams::Question {
            prompt: instructions.unwrap_or_else(|| t(Msg::PolicyQuestion).into_owned()),
            options,
            asker: Some(t(Msg::PolicyAsker).into_owned()),
            about: None,
        };
        let (panel, answer) = self.host.asks.push_with_id(question);
        view.policy_panel = Some((intervention, panel));
        drop(views);
        let client = self.client.clone();
        tokio::spawn(async move {
            // A refusal — esc — leaves the intervention waiting rather than
            // picking something on the person's behalf. `/policy` is still
            // there when they decide.
            if let Some(chosen) = answer
                .await
                .ok()
                .flatten()
                .and_then(crate::ask::Reply::into_value)
            {
                client.invoke_policy(&chosen, Some(panel));
            }
        });
    }

    fn policy_reply(
        &self,
        request: PolicyInvocation,
        output: String,
        failed: Option<bool>,
    ) -> bool {
        let mut views = self.client.view.lock().expect("client poisoned");
        let visible = views.on_screen == request.session;
        let Some(view) = views.sessions.get_mut(&request.session) else {
            return false;
        };
        let Some((intervention, panel)) = view.policy_panel.as_ref() else {
            return false;
        };
        if intervention.id != request.intervention {
            return false;
        }
        if failed == Some(false) {
            if request.instructions {
                if !visible {
                    return false;
                }
                let repeat = std::mem::replace(&mut view.policy_instructions_shown, true);
                let intervention = intervention.clone();
                drop(views);
                // Keep one copy in scrollback. Reopen later reads in the
                // question itself, with the same allowed choices.
                if !repeat {
                    self.say(&output);
                }
                self.ask_about_policy(intervention, repeat.then_some(output));
                return true;
            }
            self.host.asks.withdraw(*panel);
            view.policy_panel = None;
        }
        drop(views);
        if !visible {
            return false;
        }
        if !output.is_empty() {
            if failed == Some(true) {
                self.say_refused(&output);
            } else {
                self.say(&output);
            }
        }
        true
    }

    /// Put a line of the UI's own into the conversation.
    ///
    /// A block like any other, so it scrolls, folds and is dumped on exit with
    /// everything else — the alternative is a status line that has to be read
    /// before something overwrites it.
    fn say(&self, text: &str) {
        let mut stream = self.host.stream.write().expect("stream poisoned");
        let mut w = stream.writer("commands");
        w.emit(
            crate::block::Coord::default(),
            Arc::new(crate::content::CommandSaid {
                text: text.to_string(),
                refused: false,
            }),
        );
    }

    fn show_qr(&self, data: &str) {
        let Some(code) = crate::qr::CodeBlock::new(data) else {
            return;
        };
        let mut stream = self.host.stream.write().expect("stream poisoned");
        let mut w = stream.writer("commands");
        w.emit(crate::block::Coord::default(), Arc::new(code));
    }

    /// The agent's own events: they move the status line and answer the
    /// commands that asked for something, and nothing else. Content is not
    /// read from here — the transcript folds the log.
    ///
    /// Returns whether any of that changed what is drawn. Most of what arrives
    /// does not: a streamed delta is in the transcript already, and this event
    /// is the same news in another shape, so a frame for it would recompose the
    /// picture that is already on the screen.
    fn on_event(&self, event: AgentEvent) -> bool {
        // Before anything else, and whoever is on screen: the arms below drop
        // the lead's turn events while a member is looked at.
        let replay_ended = match &event {
            AgentEvent::Accepted { command, .. } | AgentEvent::Rejected { command, .. } => {
                self.client.finish_replay(command)
            }
            _ => false,
        };
        let settled = self.settle_asks(&event);
        let changed = self.on_event_drawn(event);
        if replay_ended {
            self.host.moment.write().expect("moment poisoned").scroll =
                crate::moment::ScrollPos::BOTTOM;
        }
        changed || settled || replay_ended
    }

    fn on_event_drawn(&self, event: AgentEvent) -> bool {
        use crate::moment::Activity;
        match event {
            // Content: a fact of the session on screen, folded once.
            AgentEvent::Fact(committed) => {
                // A member's reply says how big its context has grown, which is
                // what the team panel shows of it.
                if let atomcode_kernel::session::SessionEvent::AssistantMessage {
                    meta: Some(meta),
                    ..
                } = &committed.event
                {
                    self.members.used(&committed.session, meta.used_tokens);
                }
                if !self.client.keep(&committed) {
                    return false;
                }
                // The lead's latest words, for whether its turn ran past a
                // screenful — one of the reasons for a recap.
                if let atomcode_kernel::session::SessionEvent::AssistantMessage { text, .. } =
                    &committed.event
                {
                    if !text.trim().is_empty() && committed.session == self.client.root() {
                        *self.last_reply.lock().expect("reply poisoned") = text.clone();
                    }
                }
                self.host
                    .absorb_logged(&atomcode_kernel::session::LoggedEvent {
                        seq: committed.seq,
                        at: committed.at,
                        event: committed.event.clone(),
                    });
                // What an undo took back is the whole log's to say, so it is
                // read off the facts rather than folded fact by fact.
                if matches!(
                    committed.event,
                    atomcode_kernel::session::SessionEvent::Rewound { .. }
                        | atomcode_kernel::session::SessionEvent::Interrupted { .. }
                ) {
                    self.mark_undone();
                }
                // The other road a stopped turn ends on (see `Moment::retract`),
                // and the one that names it: the runtime's `TurnComplete` does
                // not carry the turn on every host.
                if let atomcode_kernel::session::SessionEvent::TurnEnd {
                    turn,
                    stop: atomcode_kernel::event::StopReason::Cancelled,
                    ..
                } = committed.event
                {
                    if let Some(retract) = self
                        .host
                        .moment
                        .write()
                        .expect("moment poisoned")
                        .retract
                        .as_mut()
                    {
                        retract.turn = Some(turn);
                    }
                    self.try_retract();
                }
                // The turn's opening line is on screen now (its own message,
                // normally; an assistant's first word for a turn nobody typed).
                // Let the working status catch up — it was armed at `TurnStarted`
                // and held back so it never draws above this line. Structural
                // facts (`TurnStart`/`TurnEnd`/`Titled`) draw nothing, so they do
                // not spend the arm — otherwise the spinner would settle on the
                // `TurnStart` that the log writes *before* the message.
                // The message whose picture was being recognised is logged now,
                // so the pre-turn `正在识别图片` line is done — cleared here rather
                // than only in `settle_working` because a picture steered into a
                // running turn arms no start for that to spend.
                if matches!(
                    committed.event,
                    atomcode_kernel::session::SessionEvent::UserMessage { .. }
                ) {
                    self.host.stop_recognizing();
                }
                let person_coming = |turn: u64| {
                    self.client.sent_and_waiting()
                        || *self.person_turn.lock().expect("person turn poisoned") == Some(turn)
                };
                if opens_a_turn_on_screen(&committed.event, person_coming)
                    && !self.host.settle_working()
                {
                    // Nothing was armed — the turn's start has not reached
                    // this screen yet. The facts come by the feed and the
                    // start by the runtime, two roads with no order between
                    // them, and when the fact wins, the arm that follows
                    // waits for a fact that has already gone by: the line
                    // stayed down for the whole turn. It cost a person five
                    // minutes of blank screen against a model that had
                    // opened its stream and gone quiet.
                    //
                    // The agent's own status is the other half, and it comes
                    // by the same road as the facts, ahead of them (it is set
                    // when the turn opens) — so it is here, and it is true.
                    // Raised only from idle, and only on a fact, so the row
                    // still lands under the message the arm existed to
                    // protect, and a stop in progress is not written over.
                    let idle = self.host.moment.read().expect("moment poisoned").activity
                        == Activity::Idle;
                    if idle
                        && matches!(
                            self.client.status_of(&self.client.session()),
                            Some(AgentStatus::Working)
                        )
                    {
                        self.set_activity(Activity::Working);
                    }
                }
                true
            }
            AgentEvent::Described { description } => {
                let refresh_allowance = description.session == self.client.session()
                    || description.session == self.client.root();
                self.client.describe(&description);
                self.client.refresh_model_selection(&description.session);
                // Keep the status row's context window in step with the screen
                // agent's mounted model. Read it back off the screen agent's
                // description (not the one that just arrived, which may be a team
                // member's), so switching models moves the denominator the row
                // shows the used tokens against. A change is stale — the footer
                // must repaint to show the new window.
                let described = self.client.described();
                let window = described
                    .as_ref()
                    .and_then(|d| d.context_window)
                    .unwrap_or(0);
                let model = described
                    .as_ref()
                    .and_then(|d| d.model.clone())
                    .unwrap_or_default();
                // The thinking level, on the same terms as the window and the
                // model: it is the agent's, and the row draws it beside the
                // model the way tuix does (`glm-5 [high]`).
                let effort = described.as_ref().and_then(|d| d.reasoning_effort);
                let member_cwd = self.client.member_cwd();
                let changed = {
                    let mut moment = self.host.moment.write().expect("moment poisoned");
                    // An agent describing itself is what a `/login` or `/provider`
                    // that brought a provider back looks like from here. Whether a
                    // turn would now be taken is the host's to say, so it is asked
                    // again rather than assumed: a session whose sign-in expired
                    // still has an agent that describes itself.
                    if description.session == moment.lead {
                        self.recheck_readiness(moment.lead.clone());
                    }
                    let changed = moment.ctx_window != window
                        || moment.model != model
                        || moment.effort != effort
                        || moment.member_cwd != member_cwd;
                    let cleared_allowance = refresh_allowance
                        && (moment.allowance.take().is_some()
                            | !std::mem::take(&mut moment.quota).is_empty());
                    if refresh_allowance {
                        self.allowance_generation.fetch_add(1, Ordering::SeqCst);
                        self.failed_generation.store(0, Ordering::SeqCst);
                        // The failed-run exemption must not reach across a
                        // model switch: a pre-switch reply is about the
                        // previous provider. Recording the switch's own
                        // generation as the figures mark blocks replies older
                        // than the switch while still letting post-switch
                        // pre-run replies through.
                        self.allowance_figures_generation.store(
                            self.allowance_generation.load(Ordering::SeqCst),
                            Ordering::SeqCst,
                        );
                    }
                    moment.ctx_window = window;
                    moment.model = model;
                    moment.effort = effort;
                    moment.member_cwd = member_cwd;
                    changed || cleared_allowance
                };
                if refresh_allowance {
                    *self.allowance_checked.lock().expect("allowance poisoned") = None;
                    self.allowance_nudged.store(false, Ordering::SeqCst);
                    self.check_allowance(false, false);
                }
                // The providers rows too, and only now that the moment is free:
                // `refresh_providers` writes the same lock this branch held, and
                // a status row that names the account has to be marked against
                // the model that just landed — a description is the one moment
                // that knows both moved.
                changed | self.refresh_providers()
            }
            AgentEvent::Accepted { command, turn, .. } => {
                self.client.answered(&command);
                if turn.is_some() {
                    *self.person_turn.lock().expect("person turn poisoned") = turn;
                }
                // The turn has the message, so what was waiting has stopped
                // waiting: off the panel, by the receipt this screen sent it
                // under. The transcript draws it from here on — for a line that
                // folded into the running turn and for one that turned out to
                // open a turn of its own alike, which is why this does not read
                // `steered`. (`AgentEvent::Steered` tells the log's readers the
                // same moment; the panel no longer reads it.)
                self.host.claimed(&command)
            }
            AgentEvent::Rejected { command, error } => {
                if command.starts_with(POLICY_RECEIPT) {
                    let mut views = self.client.view.lock().expect("client poisoned");
                    let Some(request) = views.policy_invocations.remove(&command) else {
                        return false;
                    };
                    if request.session != views.on_screen {
                        return false;
                    }
                }
                if let Some(line) = self
                    .client
                    .view
                    .lock()
                    .expect("client poisoned")
                    .turn_invocations
                    .remove(&command)
                {
                    self.host.echo_command(&line);
                }
                self.client.answered(&command);
                // A queued line already handed back when its view was left
                // mid-stop (`Host::take_stopped`): this is the refusal that was
                // expected, not news.
                if matches!(error, atomcode_kernel::event::CommandError::NotRunning)
                    && self
                        .host
                        .moment
                        .write()
                        .expect("moment poisoned")
                        .handed_back
                        .remove(&command)
                {
                    return false;
                }
                // A queued line the person's stop withdrew. It is on its way
                // back to the composer (or out again, for `Ctrl+X`), so it is
                // neither a failure to report nor a reason to put the last
                // prompt back.
                if matches!(error, atomcode_kernel::event::CommandError::NotRunning)
                    && self.host.withdraw_queued(&command)
                {
                    // The turn may already be over — the stop lost the race to
                    // its own end, and there is no turn end still to come to
                    // settle this. Otherwise the turn end does it.
                    let over = !self
                        .host
                        .moment
                        .read()
                        .expect("moment poisoned")
                        .turn_in_flight();
                    if over {
                        self.settle_withdrawn();
                    }
                    return true;
                }
                // A rejected send is not still waiting in the model inbox.
                // Restore the text belonging to this receipt, not the most
                // recent send when several messages were submitted in a row.
                let rejected_text = self.host.remove_queued(&command);
                // A send that never became a turn produces no message fact to
                // take the `正在识别图片` line down; do it here.
                self.host.stop_recognizing();
                // **把话退回输入框。** 提交时输入框已经清了,而被拒的提交
                // 永远不会成为一条事实 —— 于是既不在屏上、也不在上箭头的
                // 历史里,打了多长都一样没了。只在输入框空着的时候退,
                // 和 Escape 那一臂同一条规矩:人已经在打别的了就不覆盖。
                {
                    let mut m = self.host.moment.write().expect("moment poisoned");
                    if m.input.is_empty() {
                        if let Some(sent) =
                            rejected_text.or_else(|| m.last_sent.as_deref().cloned())
                        {
                            m.input = sent;
                            m.caret = m.input.len();
                            m.history_at = None;
                            m.draft.clear();
                        }
                    }
                }
                self.say_refused(&t(Msg::NotDelivered {
                    error: &crate::commands::refusal_words(&error),
                }));
                true
            }
            AgentEvent::Request { id, kind, payload } => {
                self.ask(id, &kind, payload);
                true
            }
            // A hard policy boundary stopped the turn and the person has to say
            // how to go on (`docs/adr/0021` §8,
            // `docs/plans/2026-09-18-tui-panels-and-commands-inventory.md` A7).
            // It used to arrive and vanish: the turn ended, the screen said
            // nothing, and the only way on was to know that `/policy` existed.
            AgentEvent::PolicyIntervention { intervention } => {
                self.ask_about_policy(intervention, None);
                true
            }
            AgentEvent::ToolCallStreaming {
                name, arguments, ..
            } => {
                // Raw handle observations belong to the lead. A selected team
                // member is projected from its own facts, never the lead's IO.
                if self.client.session() != self.client.root() {
                    return false;
                }
                let mut moment = self.host.moment.write().expect("moment poisoned");
                let now = moment.now;
                if moment
                    .generation
                    .tool_stream(name.as_deref(), &arguments, now)
                {
                    moment.quiet_since = Some(now);
                    true
                } else {
                    false
                }
            }
            AgentEvent::ToolProgress { call_id, message } => {
                self.host.tool_progress(&call_id, &message)
            }
            AgentEvent::StreamRecovery {
                attempt,
                max_attempts,
                recovered,
            } => {
                use crate::i18n::product::{t as product_t, Msg as ProductMsg};
                let message = product_t(if recovered {
                    ProductMsg::StreamRecoverySucceeded
                } else {
                    ProductMsg::StreamRecoveryRunning {
                        attempt,
                        max_attempts,
                    }
                })
                .into_owned();
                self.host.say_for(message, false, 6_000);
                true
            }
            AgentEvent::Invoked {
                id, output, failed, ..
            } => {
                if id.starts_with(POLICY_RECEIPT) {
                    let policy = self
                        .client
                        .view
                        .lock()
                        .expect("client poisoned")
                        .policy_invocations
                        .remove(&id);
                    return policy
                        .is_some_and(|request| self.policy_reply(request, output, failed));
                }
                let memory_session = self
                    .client
                    .view
                    .lock()
                    .expect("client poisoned")
                    .memory_invocations
                    .remove(&id);
                if memory_session
                    .as_ref()
                    .is_some_and(|session| *session != self.client.session())
                {
                    // A late read belongs to the session that requested it.
                    return false;
                }
                if memory_session.is_some() && failed == Some(false) {
                    let sheet = crate::sheet::Sheet::doc(crate::sheet::Doc::new(
                        "memory",
                        Vec::new(),
                        memory_tabs(&output).unwrap_or_else(|| {
                            vec![crate::sheet::DocTab::new("memory", output.clone())]
                        }),
                    ));
                    if self.host.open_sheet(sheet) {
                        return true;
                    }
                }
                let invocation = self
                    .client
                    .view
                    .lock()
                    .expect("client poisoned")
                    .turn_invocations
                    .remove(&id);
                if let Some(line) = invocation {
                    self.host.stop_recognizing();
                    if failed == Some(false) {
                        let notice = self.client.described().and_then(|description| {
                            crate::commands::skill_spelling_notice(&description.commands, &line)
                        });
                        if let Some(notice) = notice {
                            self.say(&notice);
                            return true;
                        }
                        return false;
                    }
                    self.host.echo_command(&line);
                }
                // Starting a goal already submits its condition as the user
                // message. Keep the short acknowledgement in the reserved tip
                // row instead of inserting a command block ahead of that input.
                if failed == Some(false)
                    && [crate::i18n::Locale::En, crate::i18n::Locale::ZhCn]
                        .into_iter()
                        .any(|locale| {
                            output
                                == crate::i18n::product::t_with(
                                    locale,
                                    crate::i18n::product::Msg::GoalStarted,
                                )
                        })
                {
                    self.host.say_for(output, false, 3_000);
                    return true;
                }
                if !output.is_empty() {
                    if failed == Some(true) {
                        self.say_refused(&output);
                    } else {
                        self.say(&output);
                    }
                }
                true
            }
            // The session's own status follows its turn events below; a
            // member's is the member strip's.
            AgentEvent::StatusChanged { session, status } => {
                let on_screen = self.client.status(&session, status);
                let mut changed = self.members.set_status(&session, status);
                // A member on screen has no turn events on this connection —
                // those are the root's — so its status is what moves the line.
                if on_screen && session != self.client.root() {
                    use crate::moment::Activity;
                    changed |= self.set_activity(match status {
                        AgentStatus::Idle => Activity::Idle,
                        AgentStatus::Working => Activity::Working,
                        AgentStatus::Stopping => Activity::Stopping,
                    });
                    // And its turn's end, for the same reason: a member's turn
                    // events are not on this connection, so its going idle is
                    // the turn ending — what was queued behind it goes with the
                    // turn, and what a stop withdrew is settled here, as the
                    // lead's is at `TurnComplete`. Without it a stop pressed on
                    // a member's screen settled nothing, and the lines it
                    // withdrew were cleared with the view.
                    if status == AgentStatus::Idle {
                        self.host.clear_steering();
                        self.settle_withdrawn();
                        changed = true;
                    }
                } else if on_screen
                    && status == AgentStatus::Idle
                    && self.client.settled()
                    && !self
                        .host
                        .moment
                        .read()
                        .expect("moment poisoned")
                        .cancellation_pending
                {
                    // The lead's own line is moved by its turn events, which say
                    // more than a status does — but only while they arrive. When
                    // one does not, the claim on screen (正在停止, most of all)
                    // has nothing to take it back, and it stood until the next
                    // turn. The agent saying it is idle, with nothing sent to it
                    // still unclaimed, is the backstop: the screen never keeps
                    // insisting on work the agent says is over.
                    changed |= self.set_activity(crate::moment::Activity::Idle);
                    // A stop settles there too, when no turn end is still to
                    // come: one that never opened (stopped before it began) has
                    // none. While one is open its end is still on its way, by
                    // another road than this status, and settling ahead of it
                    // would have that end wipe the resent lines off the panel.
                    if !self.host.moment.read().expect("moment poisoned").turn_open {
                        self.settle_withdrawn();
                    }
                }
                changed
            }
            AgentEvent::AgentAdded { description } => {
                if description.parent.as_deref() != Some(self.client.root().as_str()) {
                    return false;
                }
                self.client.member(&description.session, true);
                let name = description
                    .member
                    .as_ref()
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| {
                        description
                            .session
                            .rsplit('/')
                            .next()
                            .unwrap_or(&description.session)
                            .to_string()
                    });
                self.members.note(
                    &description.session,
                    Member::new(name, description.label.clone(), false),
                );
                // Followed from the start, for what the panel says of it.
                self.client.watch_member(&description.session);
                self.client.describe(&description);
                let member_cwd = self.client.member_cwd();
                self.host
                    .moment
                    .write()
                    .expect("moment poisoned")
                    .member_cwd = member_cwd;
                true
            }
            AgentEvent::AgentRemoved { session } => {
                self.client.member(&session, false);
                // Not on the panel any more — a stopped member is not one of
                // the rows — but its log is kept for `/agents`, which lists
                // every member and switches to any of them (`docs/adr/0023` §5).
                let kept = self.members.mark_gone(&session);
                // And if the screen was on it, the lead takes the screen back.
                // The panel has no row for a stopped member to switch back
                // from, so without this the person would be left reading a
                // conversation with nothing on screen offering a way out.
                if self.client.session() == session && session != self.client.root() {
                    let root = self.client.root();
                    self.switch_to(&root);
                }
                // After the screen has left it, so a member that was on screen
                // is let go too.
                self.client.unwatch_member(&session);
                kept
            }
            // The turn events on this connection are the root's: a member on
            // screen is moved by its status instead.
            AgentEvent::TurnStarted { .. }
            | AgentEvent::TurnComplete { .. }
            | AgentEvent::Cancelled
            | AgentEvent::Steered { .. }
                if self.client.session() != self.client.root() =>
            {
                false
            }
            // Arm the working line rather than raise it here: it settles when the
            // turn's first fact is folded (`AgentEvent::Fact`), so "正在等待模型"
            // never paints a frame ahead of the message that started the turn.
            AgentEvent::TurnStarted { .. } => {
                let mut m = self.host.moment.write().expect("moment poisoned");
                m.turn_open = true;
                m.last_turn_stop = None;
                m.cancellation_pending = false;
                // A row the pointer lit last turn is let go of, unless the keys
                // are on the panel: it is what keeps a team panel open that a
                // person opened, and once a new turn runs, a team that goes
                // idle again should fold again (`modules::team::all_resting`).
                if !m.team_keyboard {
                    m.team_cursor = None;
                }
                // A guess about what follows the LAST turn. The composer's own
                // submit clears it, but a turn can start without one — a
                // background result coming home, a resend, `/init`, a loop
                // wake-up — and the guess then outlived the turn it was about.
                m.suggestion = None;
                drop(m);
                // A new turn: what decides its recap starts afresh, and one
                // still on its way for the last turn is no longer wanted. A
                // person already elsewhere when it starts has not watched it.
                self.drop_recap();
                *self.turn_began.lock().expect("turn poisoned") = Some(std::time::Instant::now());
                self.away_this_turn
                    .store(!self.focused.load(Ordering::SeqCst), Ordering::SeqCst);
                self.last_reply.lock().expect("reply poisoned").clear();
                self.host.arm_working()
            }
            // A cancel (whoever asked for it) or a failure can end the turn with
            // words still in the inbox — nothing folded them, and no `Steered` is
            // coming. The panel is a claim about the model's inbox, so it goes
            // with the turn rather than lying about work that will not happen. The
            // `已中断` note is not raised here: a self-cancel already marked it on
            // the key (`Action::Escape`), and an internal cancel must not.
            event @ (AgentEvent::TurnComplete { .. } | AgentEvent::Cancelled) => {
                // Persistence can fail before a TurnEnd fact is committed. The
                // runtime terminal still gives the displayed outcome in that case.
                let outcome_changed = if let AgentEvent::TurnComplete { reason, .. } = &event {
                    let mut m = self.host.moment.write().expect("moment poisoned");
                    m.last_turn_stop.replace(*reason) != Some(*reason)
                } else {
                    false
                };
                // Lines a stop withdrew are settled once the turn is over:
                // resubmitting now no longer meets `Busy`. The withdrawal
                // receipts precede the turn's end on this connection, so every
                // line they named is in `withdrawn` by now. The panel is
                // cleared first, so a line `Ctrl+X` sends back into the inbox
                // is listed afresh rather than wiped.
                self.host.clear_steering();
                // At `TurnComplete` only: a cancelled turn ends `Cancelled` and
                // then `TurnComplete`, and a line resent at the first would be
                // wiped off the panel by the second.
                let mut suggestion_changed = false;
                if matches!(event, AgentEvent::TurnComplete { .. }) {
                    let was_open = {
                        let mut m = self.host.moment.write().expect("moment poisoned");
                        if matches!(
                            event,
                            AgentEvent::TurnComplete {
                                reason: atomcode_kernel::event::StopReason::PromptRejected,
                                ..
                            }
                        ) && m.input.is_empty()
                        {
                            if let Some(sent) = m.last_sent.as_deref().cloned() {
                                m.input = sent;
                                m.caret = m.input.len();
                                m.history_at = None;
                                m.draft.clear();
                            }
                        }
                        let was_open = std::mem::take(&mut m.turn_open);
                        m.cancellation_pending = false;
                        if let Some(retract) = m.retract.as_mut() {
                            retract.ended = true;
                        }
                        was_open
                    };
                    self.settle_withdrawn();
                    self.try_retract();
                    if matches!(
                        event,
                        AgentEvent::TurnComplete {
                            reason: atomcode_kernel::event::StopReason::Stopped,
                            ..
                        }
                    ) {
                        suggestion_changed = was_open && self.offer_current_todo();
                        self.maybe_recap();
                    } else {
                        // Ended some other way: no recap, and its start must not
                        // be read as the start of a later turn this screen did
                        // not see begin.
                        *self.turn_began.lock().expect("turn poisoned") = None;
                    }
                    // The turn thought, and it is off the screen with no lid to
                    // say so: tell the person the key, once. On the tip row, not
                    // in the conversation — it is a hint about the screen, not
                    // something that happened in the session, and a `●` line in
                    // the transcript read as one more thing the agent said. Held
                    // longer than a "saved": it arrives as the turn ends, when
                    // the eyes are on the answer.
                    if self.host.last_turn_reasoning_hidden()
                        && !self.reasoning_hinted.swap(true, Ordering::Relaxed)
                    {
                        self.host
                            .say_for(t(Msg::ReasoningHiddenHint).into_owned(), false, 10_000);
                    }
                }
                // A turn just spent some of the allowance, so this is the
                // moment the figure changed. Rate-limited inside.
                self.check_allowance(
                    matches!(
                        event,
                        AgentEvent::TurnComplete {
                            reason: atomcode_kernel::event::StopReason::Stopped,
                            ..
                        }
                    ),
                    false,
                );
                // The same turn moved what the Usage page draws, and the page
                // is the one place those figures are read for a while rather
                // than glanced at. Rate-limited inside, and only while it is
                // the page on screen.
                self.refresh_usage_if_visible();
                // A summary the turn outlived would leave 正在压缩 up on an idle
                // screen. An interrupted one arrives as a said line rather than
                // as `Compacted`/`CompactionFailed`, so the turn's own end is
                // the only fact left to take the line down. `stop_turn` covers
                // the person's stop; this covers every other way a turn ends.
                let _ = self.host.stop_compacting();
                // Cancelled only acknowledges the kernel stop. The runtime's
                // TurnComplete follows after its snapshot has settled; until
                // then a new submit can still be refused as busy.
                let closing = matches!(event, AgentEvent::Cancelled)
                    && self.host.moment.read().expect("moment poisoned").turn_open;
                if closing {
                    self.host
                        .moment
                        .write()
                        .expect("moment poisoned")
                        .cancellation_pending = true;
                }
                self.set_activity(if closing {
                    Activity::Stopping
                } else {
                    Activity::Idle
                }) | outcome_changed
                    | suggestion_changed
                    | matches!(
                        event,
                        AgentEvent::TurnComplete {
                            reason: atomcode_kernel::event::StopReason::PromptRejected,
                            ..
                        }
                    )
            }
            // A summary is being written and the request waits on it. Only the
            // slow tier announces this (a cheap fold is instant), so this is the
            // one thing that puts 正在压缩 on the live strip.
            AgentEvent::CompactionStarted { .. } => {
                let _ = self.host.start_compacting();
                true
            }
            AgentEvent::Compacted {
                diagnostic,
                trigger,
                committed,
                bytes_before,
                bytes_after,
                ..
            } => {
                let _ = self.host.stop_compacting();
                if let Some(reason) = diagnostic {
                    self.say(&atomcode_i18n::product::format_compaction_diagnostic(
                        reason.code(),
                        bytes_before,
                        bytes_after,
                        committed,
                    ));
                }
                if committed {
                    // The window just emptied, and no request has reported it yet:
                    // hand the sizes to the status row so its reading scales down
                    // at once instead of standing at the pre-fold figure until the
                    // next answer. The row lets go of it by itself when a real
                    // reading arrives — see `modules::status`.
                    self.host
                        .moment
                        .write()
                        .expect("moment poisoned")
                        .note_fold(bytes_before, bytes_after);
                    // Automatic cleanup also arrives as Compacted. Genuine
                    // summary folds already have their own transcript notice.
                    if diagnostic.is_none()
                        && matches!(
                            trigger,
                            atomcode_kernel::message::CompactTrigger::Manual { .. }
                        )
                    {
                        self.say(&t(Msg::Compacted));
                    }
                } else if diagnostic.is_none()
                    && matches!(
                        trigger,
                        atomcode_kernel::message::CompactTrigger::Manual { .. }
                    )
                {
                    self.say(&t(Msg::NothingWorthCompacting));
                }
                true
            }
            // `AgentEvent::Warning` has no arm: its text is a fact in the log,
            // which the transcript draws. A hint is in no log.
            AgentEvent::Hint(detail) => {
                // The lead's, so not a line in a member's transcript.
                if self.client.session() != self.client.root() {
                    self.host.say_for(detail, false, 6_000);
                    return true;
                }
                let mut stream = self.host.stream.write().expect("stream poisoned");
                stream.writer("commands").emit(
                    crate::block::Coord::default(),
                    Arc::new(crate::content::NoticeBlock { detail }),
                );
                true
            }
            // The other half of `Compacted`, and it used to fall through to
            // `_ => false`: a `/compact` that could not write its checkpoint
            // said nothing at all, so what a person saw was a command that did
            // not answer. Nothing else reports it — there is no notice kind for
            // it, and the runtime's own event is this one.
            AgentEvent::CompactionFailed { error, .. } => {
                let _ = self.host.stop_compacting();
                self.set_activity(Activity::Idle);
                self.say_refused(&t(Msg::CompactFailed {
                    error: &error.to_string(),
                }));
                true
            }
            AgentEvent::Error {
                message, ends_turn, ..
            } => {
                // An error can end the turn before its message is ever logged, so
                // the pre-turn recognising line has nothing to take it down — do
                // it here (a no-op when nothing is being recognised).
                self.host.stop_recognizing();
                // Said always; the line below it only when the agent is not
                // working. Not every error ends a turn — a `/cancel-all` refused
                // by an idle member, a mid-turn cost warning, a persistence
                // warning — and writing "idle" over a turn that is still running
                // takes the spinner (and the 停止中) off a screen with work on
                // it. The claim is only ever lowered here, never raised: raising
                // it belongs to the turn's own first fact.
                let working = matches!(
                    self.client.status_of(&self.client.session()),
                    Some(AgentStatus::Working) | Some(AgentStatus::Stopping)
                );
                if !working
                    && !self
                        .host
                        .moment
                        .read()
                        .expect("moment poisoned")
                        .cancellation_pending
                {
                    self.set_activity(Activity::Idle);
                    // An error that has taken the turn down takes the compaction
                    // line with it: nothing is waiting on that summary any more.
                    // Gated like the claim above, because not every error ends a
                    // turn — a cost or persistence warning landing mid-summary
                    // must not withdraw a line that is still true.
                    let _ = self.host.stop_compacting();
                }
                // 这次收尾自己会把这句话画出来(transcript 的收尾块画 `TurnEnd::error`),
                // 所以带标记的那条不再说第二遍 —— 同一段文字在同一个视图里出现两次,
                // 读起来像两件事,其实是一件。
                if !ends_turn {
                    self.say_refused(&message);
                }
                true
            }
            _ => false,
        }
    }

    /// Tell the status line what the agent is doing. `false` when it already
    /// said so: the frame would be the one already up.
    ///
    /// The host's, not this front end's: writing `activity` moves the live line,
    /// and the live line is a row of the scrollable content now — so whoever
    /// writes it has to hold the reading still across the change. That is
    /// [`Host::set_activity`]'s job, and keeping it there is what stops this
    /// route and the fact route from pinning separately.
    fn set_activity(&self, activity: crate::moment::Activity) -> bool {
        self.host.set_activity(activity)
    }

    /// Ask the agent on screen to stop, and say so only if it has something to
    /// stop.
    ///
    /// [`Activity::Stopping`] is a claim about *now*, and it has exactly one
    /// thing that can take it back: a turn ending, which arrives as
    /// `TurnComplete`/`Cancelled` — and those are only sent when a turn was
    /// running. Asking an idle agent to cancel is deliberately a no-op (the
    /// harness says so where it defines `cancel`), so a front end that writes
    /// `Stopping` first leaves the claim standing with no fact coming.
    ///
    /// What that looked like: pressing esc on an idle screen raised a live line
    /// reading 正在停止 and a status line reading 停止中, both of which stayed up
    /// until the next turn. Worse, that state is what a submission is read
    /// against — "a turn is running, so this line is steering" — so the next
    /// thing typed appeared in the steering panel as work the model was about to
    /// be handed, when in fact it opened a fresh turn ([`crate::modules::steering`]).
    ///
    /// So the command is always sent (a cancel is never wrong to ask for; it is
    /// how a turn that just opened and has not yet marked itself working is
    /// still stoppable — including the arm window, where the turn is in flight
    /// but `activity` still reads `Idle` until its first fact), and the *words*
    /// are said only while the agent is visibly working. Both routes that move
    /// `activity` to `Working` — the status stream and `Host::settle_working` —
    /// only fire for a real in-flight turn, so `Working` here means one is.
    ///
    /// [`Activity::Stopping`]: crate::moment::Activity::Stopping
    fn stop_turn(&self, client: &AgentClient) {
        client.cancel();
        // A stop during the pre-turn recognising gap has no turn to stop yet, but
        // the `正在识别图片` line still has to come down (activity is Idle there, so
        // the `Working` branch below would never reach it).
        self.host.stop_recognizing();
        // A compaction stopped mid-summary is the one ending that arrives as a
        // said line rather than as an event of its own (`CompactionCompletion::
        // Interrupted`), so the stop itself is what takes 正在压缩 down.
        let _ = self.host.stop_compacting();
        let working = {
            let moment = self.host.moment.read().expect("moment poisoned");
            moment.activity == crate::moment::Activity::Working || moment.goal_recovering()
        };
        if working {
            self.host.set_activity(crate::moment::Activity::Stopping);
        }
    }

    fn say_refused(&self, text: &str) {
        let mut stream = self.host.stream.write().expect("stream poisoned");
        let mut w = stream.writer("commands");
        w.emit(
            crate::block::Coord::default(),
            Arc::new(crate::content::CommandSaid {
                text: text.to_string(),
                refused: true,
            }),
        );
    }

    /// Open attached image `n` in the person's desktop viewer, the way clicking a
    /// file does. `image` is its bytes when the caller still had them in hand
    /// (a composer click); `None` means look them up in the session gallery (a
    /// click on a sent line in the history). The bytes are written to a temp file
    /// once — reused on later clicks — and opened on this machine's desktop.
    ///
    /// The opener is [`LocalOpener`] directly, **not** the `OpenerSvc` seam: that
    /// service is mounted in the agent runtime's plexus context, and this front
    /// end has its own — requiring it here fails ("no opener"). Direct is also the
    /// honest answer, because a person clicking in a full-screen terminal *is*
    /// sitting at the machine the picture should open on.
    ///
    /// Best-effort by design: the failures a person can do anything about (no
    /// bytes, cannot write the file) are said out loud; the open itself runs
    /// off-thread, since `act` is not async and a desktop launcher must not block
    /// the render loop.
    fn preview_image(&self, image: Option<atomcode_kernel::message::ImageContent>) {
        let path = match self.image_temp_file(image) {
            Ok(path) => path,
            Err(reason) => {
                self.say_refused(&t(Msg::ImagePreviewFailed { reason: &reason }));
                return;
            }
        };
        // Off the render loop: launching Preview.app (`open`, `xdg-open`, …) is a
        // process spawn, and `act` returns to paint. A failure here is rare and
        // not actionable, so it is left to the opener's own logging.
        let opener = self.opener.clone();
        tokio::spawn(async move {
            let _ = opener
                .open(&atomcode_capabilities::tools::OpenTarget::Path(path))
                .await;
        });
    }

    /// Hand a clicked link to the desktop's browser, and say so on the tip row:
    /// the browser may come up behind the terminal, and a click that seemed to
    /// do nothing gets clicked again. Off the render loop, like
    /// [`preview_image`](Self::preview_image), and through the same opener.
    ///
    /// Not at once: the first click of a double-click is a click too, and a
    /// double-click on an address is how a person selects it to copy — which
    /// must not also throw a browser in front of them. So it waits out
    /// [`MULTI_CLICK`] and opens only if no press came in the meantime.
    ///
    /// A refusal is said, not swallowed: over SSH or with no display the
    /// opener declines, and "opening…" followed by nothing would be a screen
    /// that says it did something it did not.
    fn open_link(&self, url: String) {
        let presses = self.presses.clone();
        let seen = presses.load(Ordering::SeqCst);
        let host = self.host.clone();
        let opener = self.opener.clone();
        let wake = self.wake.lock().expect("wake poisoned").clone();
        tokio::spawn(async move {
            tokio::time::sleep(MULTI_CLICK).await;
            if presses.load(Ordering::SeqCst) != seen {
                return;
            }
            let said = |text: String, refused: bool| {
                host.say(text, refused);
                if let Some(wake) = &wake {
                    let _ = wake.send(Wake::Fact);
                }
            };
            said(t(Msg::OpeningLink { url: &url }).into_owned(), false);
            if let Err(reason) = opener
                .open(&atomcode_capabilities::tools::OpenTarget::Url(url))
                .await
            {
                said(
                    t(Msg::OpenLinkFailed { reason: &reason }).into_owned(),
                    true,
                );
            }
        });
    }

    /// Decode on explicit click only. Exact content, not an attachment number,
    /// identifies previews across tools and session switches. Random private
    /// files remain alive for this TUI and are removed when it drops them.
    fn image_temp_file(
        &self,
        image: Option<atomcode_kernel::message::ImageContent>,
    ) -> Result<std::path::PathBuf, String> {
        use base64::Engine as _;
        use std::io::Write as _;
        let image = image.ok_or_else(|| t(Msg::ImageGone).into_owned())?;
        let corrupt = || t(Msg::ImageCorrupt).into_owned();
        let suffix = match image.media_type.as_str() {
            "image/png" => ".png",
            "image/jpeg" => ".jpg",
            "image/gif" => ".gif",
            "image/webp" => ".webp",
            _ => return Err(corrupt()),
        };
        // Bound base64 decoding and file writes; the desktop viewer decodes the raster.
        const MAX_ENCODED: usize = 32 * 1024 * 1024;
        if image.data.len() > MAX_ENCODED {
            return Err(corrupt());
        }
        let mut cache = self.image_files.lock().expect("image files poisoned");
        if let Some((_, file)) = cache
            .iter()
            .find(|(prior, file)| prior == &image && file.path().exists())
        {
            return Ok(file.path().to_owned());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(image.data.as_bytes())
            .map_err(|_| corrupt())?;
        let matches_type = match suffix {
            ".png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            ".jpg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
            ".gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            ".webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
            _ => false,
        };
        if !matches_type {
            return Err(corrupt());
        }
        let mut file = tempfile::Builder::new()
            .prefix("atomcode-preview-")
            .suffix(suffix)
            .tempfile()
            .map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        let path = file.path().to_owned();
        cache.push((image, file));
        Ok(path)
    }

    /// Accept visible inline completion with plain Tab, before the optional
    /// plain-Tab mode shortcut. With nothing to complete the key falls through.
    /// Menus and team navigation are handled first by the input loop.
    fn complete_with_tab(&self, press: crate::surface::KeyPress) -> bool {
        use crate::surface::{Key, Mods};
        if press.key != Key::Tab || press.mods != Mods::NONE {
            return false;
        }
        accept_ghost(&mut self.host.moment.write().expect("moment poisoned"))
    }

    /// Whether this press steps the execution mode on.
    ///
    /// The rule, ported from the reference front end so neither loses the
    /// gesture: `BackTab` (how most terminals encode Shift+Tab) and `Tab+SHIFT`
    /// (how a few do) always cycle; plain `Tab` cycles too when
    /// `ui.mode_switch_key = "tab"`, the phone's setting, where Shift+Tab
    /// cannot be sent at all. Ctrl/Alt/Cmd+Tab never cycle — those are the
    /// terminal's own chords, and a UI that swallowed them would be eating keys
    /// that were never meant for it.
    ///
    /// Plain Tab additionally yields to the completion menu and the team panel,
    /// which is the caller's business, not this predicate's: both of those are
    /// about a list that is up, and this only answers "is this the mode key".
    fn is_mode_cycle_key(&self, press: crate::surface::KeyPress) -> bool {
        use crate::surface::Key;
        // Only bare or Shift-modified chords qualify.
        if press.mods.ctrl || press.mods.alt || press.mods.cmd {
            return false;
        }
        if press.key == Key::BackTab || (press.key == Key::Tab && press.mods.shift) {
            return true;
        }
        press.key == Key::Tab && !press.mods.shift && self.host.mode_switch_on_tab()
    }

    /// Step the execution mode on to the next one, the way Shift+Tab does.
    ///
    /// The mode is asked of the screen's own state rather than tracked a second
    /// time: what the host last pushed is the truth, and a counter here would be
    /// a second answer that could disagree after a `/mode` typed at another
    /// front end.
    ///
    /// The change goes out as the command a person would type, so the key, the
    /// word and `/mode` are one implementation — delivered without the prose,
    /// the mode shows on the status row (`run_command_quietly`). Unless the
    /// person took the mode off that row: then the key would change what is
    /// allowed with nothing on screen saying so, and `/mode`'s own line says it.
    fn cycle_mode(&self) -> bool {
        // A mode the host has not reported cannot be stepped from: the next one
        // is the *following* mode, and guessing `ask` as the starting point would
        // cycle into `accept edits` on a screen whose session might be `auto`.
        // Nothing happens instead, which is the honest answer — and the update
        // that carries the mode is already on its way (`HostCommand::Mode` asked
        // at startup, `ModeChanged` after).
        let Some(mode) = self.host.moment.read().expect("moment poisoned").mode else {
            return false;
        };
        let line = format!("/mode {}", crate::commands::mode_word(mode.next()));
        let shown = self
            .host
            .moment
            .read()
            .expect("moment poisoned")
            .footer
            .shows(crate::footer::Field::Mode);
        if shown {
            self.run_command_quietly(&line);
        } else {
            self.spawn_command(&line, false, false, false);
        }
        false
    }

    /// Apply one action. Returns `true` to quit.
    fn act(&self, action: Action, client: &AgentClient) -> bool {
        use crate::moment::Activity;
        let action = if let Action::PageScroll(direction) = action {
            let m = self.host.moment.read().expect("moment poisoned");
            let rows = self
                .host
                .block_view(self.surface.size(), &m)
                .map_or(1, |view| view.rect.h.saturating_sub(1).max(1));
            Action::Scroll(direction.saturating_mul(i32::from(rows)))
        } else {
            action
        };
        let mut m = self.host.moment.write().expect("moment poisoned");
        if let (Action::Paste(text), Some(sheet)) = (&action, m.sheet.as_mut()) {
            if let crate::sheet::Page::List(list) = &mut sheet.page {
                let filter = crate::text::one_line(&crate::text::for_buffer(text));
                if !filter.is_empty() {
                    list.query.push_str(&filter);
                    list.cursor = 0;
                }
            }
            return false;
        }
        // Resolve EOF before editing bookkeeping, so deletion follows exactly the
        // same selection, history and attachment handling as the Delete key.
        let action = if action == Action::EndOfInput {
            if !m.input.is_empty() || !m.attachments.is_empty() {
                Action::DeleteForward
            } else {
                m.disarm_escape();
                if m.turn_in_flight() || m.stopping || !client.settled() {
                    m.disarm_quit();
                    return false;
                }
                if m.eof_armed && m.exit_hint_live() {
                    return true;
                }
                m.disarm_quit();
                m.eof_armed = true;
                m.notice = Some(
                    crate::moment::Notice::for_ms(t(Msg::MomentEofAgain), false, m.now, 2000)
                        .below(),
                );
                return false;
            }
        } else {
            action
        };
        if m.eof_armed {
            m.disarm_quit();
        }
        // Editing wins over process control: clearing a draft must neither
        // stop an active turn nor arm exit, including attachment-only drafts.
        let action =
            if action == Action::Cancel && (!m.input.is_empty() || !m.attachments.is_empty()) {
                Action::Clear
            } else {
                action
            };
        // Any action other than a repeat Ctrl+C disarms the "press again to quit"
        // latch, and takes the exit hint below the box down with it: an accidental
        // first press followed by real work must never leave the terminal one
        // keystroke from exit, nor the hint up while that work goes on. First,
        // before any early return below (e.g. Escape clearing a selection) can
        // skip it.
        if !matches!(action, Action::Cancel) {
            m.disarm_quit();
        }
        // The same shape, for the other latch: every action but an Escape drops
        // the pending double-tap. Someone who pressed Esc once and went back to
        // work must not find a panel under their next stray press — the gesture
        // says nothing on screen, so it has to be the quieter of the two.
        if !matches!(action, Action::Escape) {
            m.disarm_escape();
        }
        // The column up/down is keeping belongs to that run of presses.
        if !matches!(action, Action::CaretUp | Action::CaretDown) {
            m.caret_goal = None;
        }
        let deleting = matches!(action, Action::Backspace | Action::DeleteForward);
        let had_selection = deleting && m.selection.is_some_and(|selection| !selection.is_empty());
        let selected_input = if deleting && m.stream_selection.is_none() {
            self.host.field_rect().and_then(|rect| {
                m.selection.and_then(|selection| {
                    crate::modules::input::selection_range(&m, rect, selection)
                })
            })
        } else {
            None
        };
        // A highlight is a rectangle of screen cells. Anything that repaints
        // those cells with different text leaves it pointing at the wrong
        // words, so it is dropped by everything except the gestures that are
        // *about* it.
        //
        // A selection held in the conversation by what it covers is the
        // exception for scrolling: it does not point at screen cells, so moving
        // the view does not move it off its words — and keeping it is what lets
        // a person scroll to see the rest of what they picked.
        let kept_by_scroll = m.stream_selection.is_some()
            && matches!(
                action,
                Action::Scroll(_) | Action::PageScroll(_) | Action::ScrollToBottom
            );
        if !kept_by_scroll
            && !matches!(
                action,
                Action::SelectFrom(..)
                    | Action::SelectTo(..)
                    | Action::ExtendSelection(..)
                    | Action::SelectWord(..)
                    | Action::SelectLine(..)
                    | Action::CopySelection
                    | Action::ClearSelection
            )
        {
            m.stream_selection = None;
            m.edge_scroll = None;
            // Escape does the innermost thing, and the selection is the
            // innermost of them.
            if m.selection.take().is_some() && matches!(action, Action::Escape) {
                // It counts as the first tap all the same: clearing a highlight
                // is what *this* press did, and the next one is still the second
                // of a double-tap.
                m.arm_escape();
                return false;
            }
        }
        // Deleting holds the completion back until something is typed again:
        // cut an earlier line down to its first words and the rest of it must
        // not come straight back, dim, after them (`Moment::completion_held`).
        match &action {
            Action::Backspace
            | Action::DeleteForward
            | Action::DeleteWord
            | Action::DeleteToStart
            | Action::DeleteToEnd => m.completion_held = true,
            Action::Insert(_) | Action::Paste(_) | Action::Submit | Action::Clear => {
                m.completion_held = false
            }
            _ => {}
        }
        // The renderer hides the suggestion while a draft is present. Editing
        // that draft leaves the suggestion available when the field is empty again.
        // Escape discards it even while hidden, but consumes the key only when
        // it was visible and there is no turn to stop.
        if m.suggestion.is_some()
            && (matches!(action, Action::Escape)
                || (m.input.is_empty() && dismisses_suggestion(&action)))
        {
            let shown = m.input.is_empty()
                && m.secret.is_none()
                && m.activity == crate::moment::Activity::Idle
                && !m.turn_in_flight()
                && client.settled();
            m.suggestion = None;
            if shown && matches!(action, Action::Escape) {
                return false;
            }
        }
        // Typing means this is yours now, not the entry you arrowed back to.
        // The stashed draft goes: there is only one thing being composed.
        if matches!(
            action,
            Action::Insert(_)
                | Action::Backspace
                | Action::DeleteForward
                | Action::DeleteToStart
                | Action::DeleteToEnd
                | Action::Clear
                | Action::DeleteWord
                | Action::Paste(_)
                | Action::AttachImage
        ) {
            m.history_at = None;
        }
        match action {
            Action::Quit => return true,
            Action::EndOfInput => unreachable!("EOF resolved before editing"),
            Action::Submit => {
                // Continuation works even when the terminal cannot distinguish
                // modified Enter keys. Only the slash immediately before the
                // caret is consumed; text after the caret stays in place.
                let at = crate::text::snap(&m.input, m.caret);
                #[allow(clippy::string_slice, reason = "`at` comes from `snap`")]
                let continued = m.input[..at].ends_with('\\');
                if continued {
                    m.input.replace_range(at - 1..at, "\n");
                    m.caret = at;
                    m.history_at = None;
                    drop(m);
                    self.refresh_menu();
                    return false;
                }
                // A recap of the last turn landing now would go under this new
                // prompt.
                self.drop_recap();
                // The composer shows `[Pasted #N …]` markers to stay terse; the
                // model gets the whole paste — put the bodies back before
                // anything reads the text.
                let text = crate::moment::expand_pastes(&m.input, m.pastes.as_slice());
                let mut text = text.trim().to_string();
                // A recalled line's markers point at images only the gallery still
                // holds — the send queue drained on their first submit. Re-attach
                // them under fresh numbers (`[Image #old]`→`[Image #new]`) so the
                // picture is sent, and re-recognised, again. Done once here at
                // submit rather than on every recall keystroke; freshly-attached
                // markers already on the queue are left alone.
                m.attachments.rehydrate_recalled(&mut text);
                // Take the pictures the text still shows before the text is
                // cleared: what was written and what was attached have to be
                // decided together, or an attachment can outlive the marker
                // that was the only reason it was going.
                let images = m.attachments.take_shown(&text);
                m.input.clear();
                m.clear_pastes();
                m.caret = 0;
                // 这句猜的是「刚才那个回合之后也许会说什么」。话已经说出去了,
                // 那个回合过去了 —— 留着的话,下一个回合结束、而新的建议没来
                // (模型没答上来)时,人会看到一句针对更早以前的建议。
                m.suggestion = None;
                m.history_at = None;
                m.draft.clear();
                m.scroll = crate::moment::ScrollPos::BOTTOM;
                drop(m);
                self.refresh_menu();
                if text.is_empty() {
                    return false;
                }
                // `!cmd` 先看 —— 它既不是命令,也不是发给模型的话。只有启动器
                // 填了那条缝时才算数;没填的前端(daemon / ACP)里 `!git status`
                // 照旧是一句话,而不是一条“本该能跑却默默没跑”的命令。
                if let Some(command) = crate::shell::asks_for_shell(&text) {
                    if let Some(shell) = self
                        .ctx
                        .lock()
                        .expect("ctx poisoned")
                        .as_ref()
                        .and_then(|ctx| ctx.service::<ShellSvc>())
                    {
                        self.run_locally(text.clone(), command.to_string(), shell);
                        return false;
                    }
                }
                // `$name [task]` is the compact spelling of `/skills name
                // [task]`. A menu pick normalises either yen sign to `$`, and
                // a fully typed shortcut reaches the same gateway. The marker must
                // be the first character (see `skill_prefix`), so currency and
                // shell variables in ordinary prose remain ordinary prose.
                let described = self.client.described();
                let command = skill_command(&text, |name| {
                    described.as_ref().is_some_and(|description| {
                        crate::commands::catalog_command_starts_turn(
                            &description.commands,
                            "skills",
                            name,
                        )
                    })
                });
                if let Some(command) = command {
                    if self.run_image_skill_command(&command, &images) {
                        return false;
                    }
                    if !images.is_empty() {
                        self.say_refused(&t(Msg::CommandCarriesNoPictures {
                            count: images.len(),
                        }));
                    }
                    self.run_typed_command(&command);
                    return false;
                }
                // A slash *command* goes to the command surface, everything else
                // to the model. The one place the two are told apart — and a
                // filesystem path that merely begins with `/` (`/Users/me/x.png`)
                // is NOT a command: it reaches the model untouched instead of
                // erroring with "没有 /Users/… 这条命令".
                if crate::command::looks_like_command(&text) {
                    if self.run_image_skill_command(&text, &images) {
                        return false;
                    }
                    // Image-capable catalog commands were handled above. Remaining
                    // management commands cannot use the pictures already drained
                    // from the composer: say so rather than silently dropping them.
                    if !images.is_empty() {
                        self.say_refused(&t(Msg::CommandCarriesNoPictures {
                            count: images.len(),
                        }));
                    }
                    self.run_typed_command(&text);
                    return false;
                }
                // One command. Whether it starts a turn or folds into the one
                // running is the pump's call, not the screen's.
                //
                // What the screen does know is whether a turn is *already*
                // running, and only then is this steering. Said between turns it
                // opens a new turn and reaches the model immediately — there is
                // no gap to fill, and `Steered` will never come to close a panel
                // that was opened for it.
                self.host.sending(&text);
                let steering = {
                    let m = self.host.moment.read().expect("moment poisoned");
                    m.turn_in_flight()
                        || matches!(
                            client.status_of(&client.session()),
                            Some(AgentStatus::Working | AgentStatus::Stopping)
                        )
                };
                // A picture bound for a text-only model is turned into text by the
                // VL helper before the turn opens; show `正在识别图片` until the
                // turn's first fact arrives, so the screen is not blank meanwhile.
                let recognizing =
                    !images.is_empty() && client.described().is_some_and(|d| !d.supports_vision);
                // Persist the sent images to the content-addressed cache so a
                // later arrow-up (or a resumed session) can re-attach their bytes
                // instead of a bare marker. Best-effort, off the moment lock; the
                // bytes are already normalised, so nothing here re-inflates.
                if let Some(dir) = self.host.image_cache() {
                    for image in &images {
                        crate::image_cache::write(&dir, image);
                    }
                }
                // 人在本地跑过的那几条,跟这一句一起过去 —— 取走,不重发。
                let context = std::mem::take(
                    &mut self
                        .host
                        .moment
                        .write()
                        .expect("moment poisoned")
                        .pending_context,
                );
                let id = client.send_with(text.clone(), images, context);
                if recognizing {
                    self.host.start_recognizing();
                    // Put the message in the conversation now, in flow, rather
                    // than leaving the screen with only the bottom `正在识别图片`
                    // strip for the seconds recognition takes. Taken down when the
                    // real, logged user line arrives (`Host::clear_echo`).
                    self.host.open_echo(text.clone());
                }
                if steering {
                    self.host.add_steering(&id, &text);
                    if self.host.moment.read().expect("moment poisoned").activity == Activity::Idle
                    {
                        if let Some(status) = client.status_of(&client.session()) {
                            match status {
                                AgentStatus::Working => {
                                    self.set_activity(Activity::Working);
                                }
                                AgentStatus::Stopping => {
                                    self.set_activity(Activity::Stopping);
                                }
                                AgentStatus::Idle => {}
                            }
                        }
                    }
                }
                return false;
            }
            Action::Insert(c) => {
                let at = crate::text::snap(&m.input, m.caret);
                if c == '!' && m.input.is_empty() {
                    m.input.push_str("! ");
                    m.caret = m.input.len();
                } else {
                    m.input.insert(at, c);
                    m.caret = at + c.len_utf8();
                }
            }
            Action::Backspace => {
                if let Some(range) = selected_input {
                    m.caret = range.start;
                    m.input.replace_range(range, "");
                } else if !had_selection && m.caret > 0 {
                    // A whole `[Image #N]` deletes as one chip: the caret sitting
                    // just past it (`caret == end`) — or, defensively, inside it —
                    // removes the marker, and since the text no longer mentions it,
                    // its attachment goes too (checked at send by `take_shown`).
                    if let Some(span) = crate::attach::marker_spans(&m.input)
                        .into_iter()
                        .find(|s| s.start < m.caret && m.caret <= s.end)
                    {
                        m.input.replace_range(span.clone(), "");
                        m.caret = span.start;
                    } else {
                        let mut at = m.caret - 1;
                        while at > 0 && !m.input.is_char_boundary(at) {
                            at -= 1;
                        }
                        m.input.remove(at);
                        m.caret = at;
                    }
                }
            }
            Action::DeleteForward => {
                if let Some(range) = selected_input {
                    m.caret = range.start;
                    m.input.replace_range(range, "");
                } else if !had_selection {
                    // The character the caret is ON, which is the one after it in
                    // byte order. Walk to the next boundary rather than assuming
                    // one byte: a `中` is three.
                    let at = crate::text::snap(&m.input, m.caret);
                    if at < m.input.len() {
                        let mut end = at + 1;
                        while end < m.input.len() && !m.input.is_char_boundary(end) {
                            end += 1;
                        }
                        m.input.replace_range(at..end, "");
                        m.caret = at;
                    }
                }
            }
            Action::DeleteToEnd => {
                let at = crate::text::snap(&m.input, m.caret);
                #[allow(clippy::string_slice, reason = "`at` comes from `snap`")]
                let end = m.input[at..].find('\n').map_or(m.input.len(), |n| {
                    if n == 0 {
                        at + 1
                    } else {
                        at + n
                    }
                });
                m.input.replace_range(at..end, "");
                m.caret = at;
            }
            Action::DeleteToStart => {
                let at = crate::text::snap(&m.input, m.caret);
                #[allow(clippy::string_slice, reason = "`at` comes from `snap`")]
                let start = m.input[..at].rfind('\n').map_or(0, |n| n + 1);
                m.input.replace_range(start..at, "");
                m.caret = start;
            }
            Action::CycleModel { forward } => {
                drop(m);
                // Read the list fresh: it carries which model is in use, and a
                // `/model` since the last read would leave a stale answer
                // stepping from the wrong place.
                self.refresh_providers();
                let next = {
                    let m = self.host.moment.read().expect("moment poisoned");
                    m.providers.model_after(forward).map(|row| row.id.clone())
                };
                // Through `/model`, which is how the panel does it too: one
                // road into a model change, and it already says what it landed
                // on. Nothing configured to step to is not an error — it is a
                // key that has nothing to do, which `/model` says better than
                // a silent no-op would.
                // With `default` for the level: a key that steps through models
                // is a quick switch, and stopping on the level picker after each
                // press turned every F2 into two choices. The endpoint's default
                // thinking level is taken; `/model` typed, or the panel, still
                // offers the levels for whoever wants to choose.
                if let Some(id) = next {
                    self.run_command(&format!("/model {id} default"));
                }
                return false;
            }
            Action::CycleEffort { forward } => {
                drop(m);
                // The list is read fresh — a `/model` or a config edit since
                // the last look would leave a stale set, and `/effort` owns
                // the words for "nothing declared" anyway.
                self.refresh_providers();
                let picked = {
                    let m = self.host.moment.read().expect("moment poisoned");
                    m.providers.live_row().and_then(|row| row.effort_pick())
                };
                let current = self
                    .client
                    .described()
                    .and_then(|d| d.reasoning_effort)
                    .map(|level| level.as_str().to_string())
                    .unwrap_or_else(|| "default".to_string());
                match crate::providers::effort_step(&current, picked, forward) {
                    Some(next) => self.run_command(&format!("/effort {next}")),
                    None => self.run_command("/effort"),
                }
                return false;
            }
            Action::DeleteWord => {
                let caret = crate::text::snap(&m.input, m.caret);
                let from = crate::text::step_word(&m.input, caret, false);
                // With the caret inside an `[Image #N]`, the whole marker goes:
                // stopping at the caret would leave its `7]` tail as text.
                let to = crate::attach::marker_spans(&m.input)
                    .into_iter()
                    .find(|s| s.start < caret && caret < s.end)
                    .map_or(caret, |s| s.end);
                m.input.replace_range(from..to, "");
                m.caret = from;
            }
            Action::CaretWordLeft => {
                m.caret = crate::text::step_word(&m.input, m.caret, false);
            }
            Action::CaretWordRight => {
                m.caret = crate::text::step_word(&m.input, m.caret, true);
            }
            Action::Clear => {
                m.clear_composer();
            }
            Action::CaretLeft => {
                // Nothing typed: left opens the background sessions, where there
                // are any. On an empty box the key had nothing to move, so it
                // takes nothing away — unlike right, which takes the suggested
                // next line. With nothing in the background there is nothing to
                // open, and the key stays what it was.
                if m.input.is_empty() && !m.bg.is_empty() {
                    let view = m.bg.clone();
                    drop(m);
                    self.host.show_bg(view);
                    if !self.host.open_bg(None) {
                        self.say(&t(Msg::BgNoPanel));
                    }
                    return false;
                }
                // Step over an `[Image #N]` as one chip rather than into it — the
                // caret must never land between a marker's characters.
                if let Some(span) = crate::attach::marker_spans(&m.input)
                    .into_iter()
                    .find(|s| s.start < m.caret && m.caret <= s.end)
                {
                    m.caret = span.start;
                } else {
                    let mut at = m.caret.saturating_sub(1);
                    while at > 0 && !m.input.is_char_boundary(at) {
                        at -= 1;
                    }
                    m.caret = at;
                }
            }
            Action::CaretRight => {
                // At the end of the line, right takes the ghost — the shell
                // gesture. Anywhere else it is still just a caret move, and
                // with no ghost it does nothing, so the key never surprises.
                if accept_ghost(&mut m) {
                    return false;
                }
                // Step over an `[Image #N]` as one chip.
                if let Some(span) = crate::attach::marker_spans(&m.input)
                    .into_iter()
                    .find(|s| s.start <= m.caret && m.caret < s.end)
                {
                    m.caret = span.end;
                } else {
                    let mut at = (m.caret + 1).min(m.input.len());
                    while at < m.input.len() && !m.input.is_char_boundary(at) {
                        at += 1;
                    }
                    m.caret = at;
                }
            }
            Action::CaretHome => {
                let at = crate::text::snap(&m.input, m.caret);
                #[allow(clippy::string_slice, reason = "`at` comes from `snap`")]
                let line = m.input[..at].rfind('\n').map_or(0, |n| n + 1);
                m.caret = line;
            }
            Action::CaretEnd => {
                let at = crate::text::snap(&m.input, m.caret);
                #[allow(clippy::string_slice, reason = "`at` comes from `snap`")]
                let end = m.input[at..].find('\n').map_or(m.input.len(), |n| at + n);
                m.caret = end;
            }

            // Inside the text they move the caret; at its edge they hand over
            // to the history. That is what an arrow key does in a shell, and
            // the composer is now tall enough for the first half to matter.
            Action::SearchHistory => {
                crate::search::begin(&mut m);
                drop(m);
                // A slash menu left up from the line the search set aside would
                // be drawn in the matches' place — and outlive the search, so
                // the Enter after accepting ran its command instead of sending
                // what was picked.
                self.refresh_menu();
                // The other moment the project's older history is worth paying
                // for — the same reason as the first press of Up, and the same
                // one-shot latch, so pressing both costs one scan and not two.
                // A search over this session's four lines is not a search.
                self.ask_for_older_history();
                return false;
            }
            Action::CaretUp | Action::CaretDown => {
                use crate::modules::input;
                let up = matches!(action, Action::CaretUp);
                // Taken, so that leaving for the history drops it too.
                let goal = m.caret_goal.take();
                let w = input::layout_width(&m, self.surface.size().0);
                let (row, col, rows) = input::caret_row(&m.input, m.caret, w);
                let inside = if up { row > 0 } else { row + 1 < rows };
                if inside {
                    // The column is kept, the way a text editor keeps it:
                    // moving down and back up lands where it started, even
                    // when a row on the way was too short to hold it.
                    let col = goal
                        .filter(|goal| goal.caret == m.caret && goal.width == w)
                        .map_or(col, |goal| goal.col);
                    let to = if up { row - 1 } else { row + 1 };
                    let landed = input::offset_at(&m.input, to, col, w);
                    // Vertical movement maps by column and can land between a
                    // marker's characters; snap it out so the chip invariant holds
                    // for Up/Down too, not only the horizontal arrows.
                    m.caret = crate::attach::snap_caret_out_of_marker(&m.input, landed);
                    m.caret_goal = Some(crate::moment::CaretGoal {
                        col,
                        caret: m.caret,
                        width: w,
                    });
                } else if up {
                    // 第一次往回翻的时候,把这个项目里别的会话打过的东西也拿来。
                    // 拿一次,而且只在有人真的去翻历史时才拿 —— 开机就扫一遍
                    // 项目的会话日志,是在替从不按上箭头的人付钱。
                    let first = m.history_at.is_none();
                    recall_back(&mut m);
                    if first {
                        drop(m);
                        self.ask_for_older_history();
                        self.refresh_menu();
                        return false;
                    }
                } else {
                    recall_forward(&mut m);
                }
            }
            Action::Paste(text) => {
                // Release the moment lock before probing the paste as a file path:
                // `image_from_path` may read and decode a file up to
                // `MAX_PATH_IMAGE_BYTES`, and holding the write lock across that
                // would freeze every reader of the moment for the whole read.
                drop(m);
                // A pasted image-*file* path is an attachment intent, not prose:
                // WeChat/iTerm2 save the clipboard image to a temp file and paste
                // its path, and Finder drag/copy types the path (or a `file://`
                // URL). Load the bytes now and drop in an `[Image #N]` marker
                // instead of leaving the raw path in the composer. A blank paste
                // can recover a clipboard image. A terminal that sends nothing
                // for Cmd+V never enters this branch.
                if let Some(image) = crate::attach::image_for_paste(&text, self.surface.as_ref()) {
                    // Only a conversation with no model at all has nowhere to put a
                    // picture; a text-only model has the runtime caption it (a
                    // configured or auto-detected VL helper) or say so on send.
                    if let Err(reason) = images_reach_the_model(client) {
                        self.say_refused(&reason);
                        return false;
                    }
                    // Only a clipboard paste answers the hint. Read the mark
                    // outside the lock so a later look recognizes this image.
                    let off_the_clipboard = text.trim().is_empty();
                    let mark = if off_the_clipboard {
                        self.surface.clipboard_image_mark()
                    } else {
                        None
                    };
                    let mut m = self.host.moment.write().expect("moment poisoned");
                    m.insert_image(image);
                    if off_the_clipboard {
                        m.clip.taken(mark);
                        m.clipboard_hint = false;
                    }
                } else if text.is_empty() && self.surface.clipboard_unresponsive() {
                    // The empty paste was a picture's door and the picture's
                    // owner never answered: say so, rather than nothing at all.
                    self.say_refused(&t(Msg::ClipboardUnresponsive));
                    return false;
                } else {
                    // A big block folds into a `[Pasted #N …]` marker rather than
                    // filling the composer; the body is put back at submit
                    // (`expand_pastes`). Paste the same block again to expand it.
                    let clean = sanitize_paste(&text);
                    let mut m = self.host.moment.write().expect("moment poisoned");
                    let now = m.now;
                    m.insert_paste(&clean, now);
                }
                // The line changed, so the slash menu may need to change with it —
                // the same refresh the fall-through path gives every line edit.
                self.refresh_menu();
                return false;
            }
            Action::AttachImage => {
                // The clipboard is read with the moment unlocked: a read copies
                // a picture's pixels out and encodes them, and the background
                // look and every agent event wait on this lock meanwhile.
                drop(m);
                // Ctrl+V is a paste attempt, not evidence of an image. SSH has
                // no access to the client's clipboard; keep this guidance on
                // the replaceable tip row instead of appending red errors.
                if self.surface.remote_clipboard() {
                    return self.paste_clipboard_text(client);
                }
                // Read first, mutate second: a clipboard with no image in it
                // must leave the composer exactly as it was, and "exactly as it
                // was" is easier to keep true when nothing was touched yet.
                //
                // No picture but text: Ctrl+V is paste. A terminal that keeps
                // the chord for itself (Windows Terminal) never sends it here;
                // one that passes it on (most Linux terminals, MobaXterm) left
                // a person pasting text with the key they always paste with
                // told 「剪贴板里没有图片」.
                let Some(image) = self.surface.clipboard_image() else {
                    if self
                        .surface
                        .clipboard_text()
                        .is_some_and(|text| !text.is_empty())
                    {
                        return self.paste_clipboard_text(client);
                    }
                    let why = if self.surface.clipboard_unresponsive() {
                        Msg::ClipboardUnresponsive
                    } else {
                        Msg::ClipboardHasNoImage
                    };
                    self.say_refused(&t(no_clipboard_picture(
                        why,
                        self.surface.remote_clipboard(),
                    )));
                    return false;
                };
                // Refused only when there is no model at all; a text-only model
                // has the runtime caption the image (a configured or auto-detected
                // VL helper) or report on send that it could not.
                if let Err(reason) = images_reach_the_model(client) {
                    self.say_refused(&reason);
                    return false;
                }
                // Read with the picture, which is where it is still the same
                // picture: the look on the next keystroke has to recognize what
                // was just taken instead of reading it as a new one.
                let mark = self.surface.clipboard_image_mark();
                let mut m = self.host.moment.write().expect("moment poisoned");
                m.insert_image(image);
                // The offer is answered.
                m.clip.taken(mark);
                m.clipboard_hint = false;
                drop(m);
                self.refresh_menu();
                return false;
            }
            // `/paste`, from the clipboard or from a named file. A picture
            // attaches; anything else goes in as text — and which it is is
            // decided here, where the clipboard lives, so it is read once.
            Action::PasteFrom(from) => {
                drop(m);
                let found = match from.as_deref() {
                    None => crate::attach::from_clipboard(self.surface.as_ref()).ok_or_else(|| {
                        t(no_clipboard_picture(
                            Msg::ClipboardHasNothing,
                            self.surface.remote_clipboard(),
                        ))
                        .into_owned()
                    }),
                    // Already placed by the command: `client.root()` here is
                    // the session id, not a directory to resolve against.
                    Some(path) => {
                        let full = std::path::Path::new(path);
                        match crate::attach::from_file(full) {
                            Ok(crate::attach::FromFile::Got(found)) => Ok(found),
                            Ok(crate::attach::FromFile::Empty) => {
                                Err(t(Msg::FileIsEmpty { path }).into_owned())
                            }
                            // 不是「读不了」:它读得了,只是粘进来对谁都没有
                            // 好处。所以这句话要说出有多大,以及该走哪条路。
                            Ok(crate::attach::FromFile::TooBig { bytes }) => {
                                Err(t(Msg::FileTooBigToPaste {
                                    path,
                                    size: &crate::content::byte_size(bytes),
                                    cap: &crate::content::byte_size(
                                        crate::attach::MAX_PASTED_TEXT_BYTES,
                                    ),
                                })
                                .into_owned())
                            }
                            Err(error) => Err(t(Msg::FileUnreadable {
                                path,
                                error: &error.to_string(),
                            })
                            .into_owned()),
                        }
                    }
                };
                match found {
                    Err(why) => self.say_refused(&why),
                    Ok(crate::attach::Pasted::Text(text)) => {
                        return self.act(Action::Paste(text), client)
                    }
                    Ok(crate::attach::Pasted::Picture(image)) => {
                        // The same gate the key goes through, and it has to be
                        // here too: this is a second door onto attaching, and a
                        // door that skipped the check would attach a picture to
                        // a session that has nowhere to send it.
                        if let Err(reason) = images_reach_the_model(client) {
                            self.say_refused(&reason);
                            return false;
                        }
                        // The fingerprint is taken before the moment is locked —
                        // it copies the picture's pixels out — and only for the
                        // clipboard road: a `/paste <file>` leaves the clipboard's
                        // own picture where it was, and still news.
                        let from_clipboard = from.is_none();
                        let mark = if from_clipboard {
                            self.surface.clipboard_image_mark()
                        } else {
                            None
                        };
                        let mut m = self.host.moment.write().expect("moment poisoned");
                        m.insert_image(image);
                        // From the clipboard, the offer is answered; from a
                        // file, the picture on the clipboard is still there.
                        if from_clipboard {
                            m.clip.taken(mark);
                            m.clipboard_hint = false;
                        }
                    }
                }
                return false;
            }
            Action::Cancel => {
                // A turn in flight: Ctrl+C stops it and clears any pending quit —
                // the same live-line pin a turn's start gets (this is the third
                // route that moves that row). Stopping counts as in-flight too. The
                // line is left alone: cancelling the model's answer is not the same
                // gesture as clearing what you were about to say next. In flight
                // by the agent's account too, as for `Action::Escape`.
                if m.turn_in_flight() || !client.settled() {
                    m.disarm_quit();
                    // The same stop as `esc`, and the queue comes back the same
                    // way: stopped is not thrown away.
                    m.resend_withdrawn = false;
                    m.stopping = true;
                    drop(m);
                    self.stop_turn(client);
                    return false;
                }
                // Idle: the two-press exit. The first Ctrl+C clears the line and
                // shows `再按 Ctrl+C 退出` below the box; a second press while it is
                // up quits; once it has expired the next press is a fresh first one.
                return m.cancel_idle();
            }
            Action::Scroll(by) => {
                // Manual navigation supersedes a drag's edge timer, even when
                // a terminal lost the release or the viewport cannot move.
                // Keep the selection; a fresh drag can arm the timer again.
                m.edge_scroll = None;
                crate::scrollbar::touch(&mut m);
                // Bounded by what is left to read, not by how much there is:
                // scrolling past the oldest line would empty the region rather
                // than show more of it.
                let max = self.host.scroll_limit(self.surface.size(), &m);
                let next = m.scroll.0 as i64 - by as i64;
                m.scroll = crate::moment::ScrollPos(next.clamp(0, max as i64) as usize);
                if by < 0 && m.scroll.0.saturating_add(40) >= max {
                    client.request_older();
                }
            }
            Action::ScrollToBottom => {
                m.edge_scroll = None;
                crate::scrollbar::touch(&mut m);
                m.scroll = crate::moment::ScrollPos::BOTTOM;
            }
            // A click on a block, resolved against the frame that was actually
            // painted. Anywhere else — the prompt, the status line, a gap — is
            // not an error, it is simply not a fold.
            Action::ClickAt(x, y) => {
                // The badge gets its click before the input rule can move the caret.
                if self.host.jump_at(x, y) {
                    m.scroll = crate::moment::ScrollPos::BOTTOM;
                    return false;
                }
                if self.host.reasoning_toggle_at(x, y) {
                    drop(m);
                    return self.act(Action::ToggleFold("reasoning"), client);
                }
                if let Some(id) = self.host.prompt_header_at(x, y) {
                    if let Some(scroll) = self.host.prompt_scroll(id, &m) {
                        m.edge_scroll = None;
                        crate::scrollbar::touch(&mut m);
                        m.scroll = crate::moment::ScrollPos(scroll);
                    }
                    return false;
                }
                // Inside the composer a click is a caret, not a fold. Checked
                // before the stream because the two never overlap and this is
                // the cheaper answer.
                if let Some(rect) = self.host.field_rect() {
                    if let Some(at) = crate::modules::input::offset_at_cell(&m, rect, x, y) {
                        // A click inside an `[Image #N]` marker opens the picture
                        // in the desktop viewer rather than moving the caret — the
                        // marker is the picture, so clicking it is asking to see it.
                        // Only when the bytes are in hand; otherwise it is ordinary
                        // text and the click is a caret like any other.
                        if let Some(n) = crate::attach::marker_at_offset(&m.input, at) {
                            if let Some(image) = m.attachments.image_at(n).cloned() {
                                drop(m);
                                self.preview_image(Some(image));
                                return false;
                            }
                        }
                        m.caret = at;
                        drop(m);
                        self.refresh_menu();
                        return false;
                    }
                }
                drop(m);
                let frame = self.host.compose(self.surface.size());
                let mut m = self.host.moment.write().expect("moment poisoned");
                if crate::terminal_image::mascot_at(&frame, m.caps.graphics, x, y) {
                    m.mascot_started = Some(m.now);
                    return false;
                }
                drop(m);
                // A click on a link opens it. The screen draws links as OSC 8
                // for the terminal to open, but this screen captures the mouse,
                // so the click comes here instead and the terminal never sees
                // it — the same reason an `[Image #N]` is opened from here. Read
                // off the frame as painted, so it is the text a person sees at
                // that cell; asked before the fold, because a URL inside a tool
                // result is something to open, not a reason to fold the call.
                if let Some(url) = frame.link_at(x, y) {
                    if let Some(url) = link_to_open(&url) {
                        self.open_link(url);
                        return false;
                    }
                }
                let Some((id, kind)) = self.host.block_at(x, y) else {
                    return false;
                };
                // A click on a sent message that carries a picture opens the
                // picture, the same as clicking its marker in the composer. The
                // hit map is per-row, not per-cell, so the block-level answer —
                // open the image the message holds — is the one available here;
                // a message is one screenshot in the overwhelmingly common case.
                if let Some(image) = self.host.result_image_at(id) {
                    self.preview_image(Some(image));
                    return false;
                }
                let markers = self.host.image_markers_at(id);
                for &n in &markers {
                    let image = self
                        .host
                        .moment
                        .read()
                        .expect("moment poisoned")
                        .attachments
                        .image_at(n)
                        .cloned();
                    if let Some(image) = image {
                        self.preview_image(Some(image));
                        return false;
                    }
                }
                // A block that carries a picture is an image message, and the only
                // reason a user line is clickable at all — so the click is an
                // open-the-picture gesture, never a fold. When the bytes are gone
                // (a `resume`d session's gallery is empty, or the text merely
                // contains the `[Image #N]` characters) it is a no-op: folding a
                // person's own message on click would be a surprise. Only blocks
                // with no picture (a tool call, a reasoning block) fall through to
                // the fold below.
                if !markers.is_empty() {
                    return false;
                }
                // Anchor the block that was clicked, not the bottom of the
                // conversation. A block that grows pushes its own header off
                // the top — click a tool call and the line you clicked is the
                // first thing to leave. Moving the view back by exactly what it
                // gained keeps that line where it was, and what appears, appears
                // *below* it.
                // `m` was dropped above, so the pin can take the moment it
                // needs without the caller's write lock in the way. Not a
                // fourth copy of the arithmetic: folding a block changes how
                // many rows there are to read, which is what every other route
                // pins against.
                //
                // Held **whether or not the reader is at the bottom**, unlike
                // the routes that fold a fact. The person pointed at this row;
                // unfolding grows the block upward and its header is the first
                // thing to leave, so the row they pointed at has to stay where
                // they pointed — and pointing at a row while at the bottom is
                // the common case, not the exception.
                self.host
                    .held_open_while(x, y, id, || self.host.toggle_block(id, kind));
                return false;
            }
            // Handing the mouse back is the answer to "I cannot select text
            // any more", so the answer has to say so where it will be read —
            // and say how to get selection without giving the pointer up at
            // all, which most people would rather do.
            // The rows as the screen draws them, at the terminal's width,
            // between a line that says what this is and one that says how to
            // get back — the terminal's own screen has no status row.
            // Those two are not cut to the width: wrapping is the terminal's
            // again out there, so a narrow window wraps them instead.
            Action::PageScroll(_) => unreachable!("page actions are resolved before locking"),
            Action::ReadTranscript => {
                let text = self.host.reading_text(&m);
                drop(m);
                let doc = crate::sheet::Doc::new(
                    "read",
                    Vec::new(),
                    vec![crate::sheet::DocTab::plain(text)],
                );
                if !self.host.open_sheet(crate::sheet::Sheet::doc(doc)) {
                    self.host.say(t(Msg::ReadUnavailable).into_owned(), true);
                }
                return false;
            }
            Action::ShowTranscript => {
                let (w, _) = self.surface.size();
                let caps = self.surface.caps();
                let lines = self.host.transcript_lines(w, &m);
                drop(m);
                let mut text = String::from("\r\n");
                let rule = |words: &str| {
                    crate::frame::Line::from_spans(vec![crate::frame::Span::styled(
                        words.to_string(),
                        crate::theme::fg(crate::theme::Role::Muted),
                    )])
                };
                text.push_str(&crate::ansi::transcript(
                    &[rule(&t(Msg::RawTop))],
                    u16::MAX,
                    caps,
                ));
                text.push_str(&crate::ansi::transcript(&lines, w, caps));
                text.push_str(&crate::ansi::transcript(
                    &[rule(&t(Msg::RawBottom))],
                    u16::MAX,
                    caps,
                ));
                self.surface.show_transcript(&text);
                return false;
            }
            // Stopped here until the shell's `fg`; on Windows there is no job
            // control to stop under, and that is said rather than nothing.
            Action::Suspend => {
                drop(m);
                if self.surface.suspend() {
                    // The shell named the window while it had it; say ours again.
                    *self.named.lock().expect("named poisoned") = None;
                } else {
                    self.host
                        .say(t(Msg::SuspendUnsupported).into_owned(), false);
                }
                return false;
            }
            Action::ToggleMouse => {
                drop(m);
                // Nothing to take on a terminal that reports no mouse: taking it
                // would only stop the terminal's own selection.
                if !self.surface.mouse() && !crate::caps::mouse_reported() {
                    let why = if crate::tmux_mouse::left_to_terminal() {
                        Msg::MouseDisabledByTmux
                    } else {
                        Msg::MouseUnreported
                    };
                    self.host
                        .say_for(t(why).into_owned(), false, MOUSE_NOTICE_MS);
                    return false;
                }
                let on = !self.surface.mouse();
                self.surface.set_mouse(on);
                if !on {
                    self.end_drags();
                }
                let text = if on {
                    t(Msg::MouseTaken).into_owned()
                } else if single_arrow_scroll_enabled() {
                    t(Msg::MouseHandedBackArrowScroll).into_owned()
                } else {
                    t(Msg::MouseHandedBack).into_owned()
                };
                // On the tip row, above the box at the right, for a few seconds:
                // it is how the keys behave now, not something that happened in
                // the conversation. Written into the conversation it stacked up,
                // one long paragraph per ctrl-g.
                self.host.say_for(text, false, MOUSE_NOTICE_MS);
                return false;
            }
            Action::HistoryBack => {
                // Same as ↑ at the top of the box, including fetching the
                // project's older lines the first time.
                let first = m.history_at.is_none();
                recall_back(&mut m);
                drop(m);
                // The line changed under whatever menu it had open: a slash or
                // `@` menu still showing the old line's rows would take the
                // next Enter for its lit row instead of sending the recalled
                // prompt.
                self.refresh_menu();
                if first {
                    self.ask_for_older_history();
                }
                return false;
            }
            Action::HistoryForward => {
                recall_forward(&mut m);
                drop(m);
                self.refresh_menu();
                return false;
            }
            Action::ToggleSettings => {
                drop(m);
                let _ = self.host.toggle_settings();
                // The rows are read when the panel opens, not once at start-up:
                // a file edited behind the screen's back is whatever the file
                // says, and a list frozen at launch would quietly lie.
                if self.host.settings_open() {
                    self.refresh_settings();
                    self.fetch_usage();
                    self.fetch_status();
                }
                return false;
            }
            // Both commands open the same panel and refresh its current data.
            Action::OpenStatus | Action::OpenUsage => {
                let tab = if matches!(action, Action::OpenStatus) {
                    crate::settings::Tab::Status
                } else {
                    crate::settings::Tab::Usage
                };
                drop(m);
                self.host.open_settings_on(tab);
                self.refresh_settings();
                self.fetch_usage();
                self.fetch_status();
                return false;
            }
            Action::OpenSetting(id) => {
                drop(m);
                self.host.open_settings_for(id);
                self.refresh_settings();
                self.fetch_usage();
                self.fetch_status();
                return false;
            }
            // Put another session on screen. The lock goes first: `switch_to`
            // draws that session and writes the moment, which is a lock this
            // guard still holds.
            Action::ToggleProviders => {
                drop(m);
                // Refused rather than silently opening a panel with no module
                // to draw it: a panel that is "up" but unmounted would take the
                // composer's rows and every key, and show nothing for either.
                if !self.host.toggle_providers() {
                    self.say(&t(Msg::NoProviderPanel));
                    return false;
                }
                // Read when the panel opens, not once at start-up: a file edited
                // behind the screen's back is whatever the file says, and a list
                // frozen at launch would quietly lie.
                if self.host.providers_open() {
                    self.refresh_providers();
                }
                return false;
            }
            // `/model`: the same providers panel, opened straight onto its model
            // list. One surface for switching and editing models, not a second
            // popup — mirrors `Action::ToggleProviders`'s refusal and refresh.
            Action::OpenModels => {
                drop(m);
                if !self.host.open_providers_on_models() {
                    self.say(&t(Msg::NoProviderPanel));
                    return false;
                }
                if self.host.providers_open() {
                    self.refresh_providers();
                }
                return false;
            }
            // 换到声明了思考强度的模型:档位就列在 providers 面板里,和挑模型
            // 同一张列表、同一套按键 —— 不是另开一个弹窗。
            Action::PickEffort {
                model,
                levels,
                note,
            } => {
                drop(m);
                // 宿主说换成了、但没存下来:挑强度那一层顶掉了「换成了」那句,
                // 这半句得先说,不然人不知道重启后这次选择就没了。
                if let Some(note) = note {
                    self.say(&note);
                }
                if !self.host.open_providers_for_effort(model, levels) {
                    self.say(&t(Msg::NoProviderPanel));
                    return false;
                }
                self.refresh_providers();
                return false;
            }
            Action::TogglePlugins => {
                drop(m);
                // Refused rather than silently opening a panel with no module to
                // draw it, the same as the providers one.
                if !self.host.toggle_plugins() {
                    self.say(&t(Msg::NoPluginPanel));
                    return false;
                }
                // Read when the panel opens: what is under `plugins/` can be
                // changed by `atomcode plugin` in another terminal, and a list
                // frozen at launch would quietly lie.
                if self.host.plugins_open() {
                    self.refresh_plugins();
                }
                return false;
            }
            Action::ToggleTools => {
                drop(m);
                if !self.host.toggle_tools() {
                    self.say(&t(Msg::NoToolPanel));
                    return false;
                }
                // Read when the panel opens, never per frame: what the model can
                // call is a fact of the running tree, and an MCP server that
                // finished connecting since last time has changed it.
                if self.host.tools_open() {
                    self.refresh_tools();
                }
                return false;
            }
            Action::ToggleMcp => {
                drop(m);
                // Refused rather than silently opening a panel with no module to
                // draw it, the same as the three above.
                if !self.host.toggle_mcp() {
                    self.say(&t(Msg::McpPanelUnavailable));
                    return false;
                }
                // Read when the panel opens, never per frame: which servers exist,
                // and whether this project is trusted, is a fact of the running
                // tree that changes without anything on this screen doing it.
                if self.host.mcp_open() {
                    self.refresh_mcp();
                }
                return false;
            }
            Action::OpenMcpServer(server) => {
                drop(m);
                if !self.host.open_mcp_on(&server) {
                    self.say(&t(Msg::McpPanelUnavailable));
                    return false;
                }
                self.refresh_mcp_on(server);
                return false;
            }
            Action::ToggleRewind => {
                drop(m);
                self.toggle_rewind_panel();
                return false;
            }
            // `/resume` brings the panel up on the sessions it already fetched:
            // put them in the moment first, then open the panel over them.
            Action::OpenResume(view) => {
                drop(m);
                self.host.show_resume(view);
                if !self.host.open_resume() {
                    self.say(&t(Msg::NoResumePanel));
                    return false;
                }
                // 开着就去问第一行聊了什么:等人按一下方向键才显示,等于第一眼
                // 看到的永远是空的。
                self.fetch_resume_preview();
                return false;
            }
            Action::LookAt(session) => {
                drop(m);
                self.switch_to(&session);
                return false;
            }
            Action::QueueAfterTurn(text) => {
                drop(m);
                self.queue_after_turn(text);
                return false;
            }
            // `/agents`, `/cd`, `/diff`, `/view`: a list to pick from or text to
            // read, at the foot of the screen like every other working panel.
            Action::OpenSheet(sheet) => {
                drop(m);
                if !self.host.open_sheet(sheet) {
                    self.say(&t(Msg::NoSheetPanel));
                }
                return false;
            }
            // `/bg` brings the panel up on the list it just fetched: the list
            // first, then the panel over it, so the cursor can land on the
            // conversation that was just moved.
            Action::OpenBg { moved, view } => {
                drop(m);
                self.host.show_bg(view);
                if !self.host.open_bg(moved) {
                    self.say(&t(Msg::BgNoPanel));
                }
                return false;
            }
            // The cycle key's action, so a modal or a command that asks for the
            // same step lands in the same place the key does.
            Action::CycleMode => {
                drop(m);
                return self.cycle_mode();
            }

            // A drag that starts on the conversation is held by what it covers
            // (`StreamSelection`), so it can run past the edge of the screen;
            // anywhere else it is the screen selection it always was.
            Action::SelectFrom(x, y) => {
                let size = self.surface.size();
                m.stream_selection = self.host.selection_view(size, &m).and_then(|view| {
                    view.row_at(y)
                        .map(|row| crate::moment::StreamSelection::at(view.col_at(x), row))
                });
                m.edge_scroll = None;
                m.selection = Some(crate::moment::Selection::at(x, y));
                return false;
            }
            // The far end moves to the click, and the release that follows
            // copies the whole of it (`CopySelection`), off-screen rows too.
            Action::ExtendSelection(x, y) => {
                if m.stream_selection.is_some() {
                    self.drag_in_conversation(&mut m, x, y, false);
                    // Shift-click extends as often as it is pressed, but once
                    // shift is let go a plain click puts the selection away —
                    // as a native selection does — rather than counting as the
                    // first plain-click extension.
                    if let Some(sel) = m.stream_selection.as_mut() {
                        sel.extended = true;
                    }
                }
                return false;
            }
            Action::SelectTo(x, y) => {
                if m.stream_selection.is_some() {
                    self.drag_in_conversation(&mut m, x, y, true);
                } else if let Some(mut sel) = m.selection {
                    sel.head = (x, y);
                    m.selection = Some(self.host.field_rect().map_or(sel, |rect| {
                        crate::modules::input::selection_without_prompt(&m, rect, sel)
                    }));
                }
                return false;
            }
            // Double- and triple-click: put the word (or the line) up as a
            // selection and copy it in one gesture, the way a terminal does.
            // `compose` reads the moment, so the guard goes first — then the
            // selection is set back on it, the same drop/compose dance as
            // `CopySelection`.
            Action::SelectWord(x, y) => {
                m.stream_selection = None;
                m.edge_scroll = None;
                drop(m);
                let frame = self.host.compose(self.surface.size());
                if let Some(sel) = frame.word_at(x, y) {
                    let sel = {
                        let m = self.host.moment.read().expect("moment poisoned");
                        self.host.field_rect().map_or(sel, |rect| {
                            crate::modules::input::selection_without_prompt(&m, rect, sel)
                        })
                    };
                    let text = frame.selected_text(&sel);
                    self.host.moment.write().expect("moment poisoned").selection = Some(sel);
                    if !text.is_empty() {
                        self.copy_text(text, t(Msg::CopiedSelection).into_owned());
                    }
                }
                return false;
            }
            Action::SelectLine(_x, y) => {
                m.stream_selection = None;
                m.edge_scroll = None;
                drop(m);
                let frame = self.host.compose(self.surface.size());
                if let Some(sel) = frame.line_at(y) {
                    let sel = {
                        let m = self.host.moment.read().expect("moment poisoned");
                        self.host.field_rect().map_or(sel, |rect| {
                            crate::modules::input::selection_without_prompt(&m, rect, sel)
                        })
                    };
                    let text = frame.selected_text(&sel);
                    self.host.moment.write().expect("moment poisoned").selection = Some(sel);
                    if !text.is_empty() {
                        self.copy_text(text, t(Msg::CopiedSelection).into_owned());
                    }
                }
                return false;
            }
            Action::ClearSelection => {
                m.selection = None;
                m.stream_selection = None;
                m.edge_scroll = None;
                return false;
            }
            // Copy on release, the way a terminal does it. The highlight stays
            // up afterwards so a person can see what they took.
            Action::CopySelection => {
                // The drag is over: whatever held the view at an edge lets go.
                m.edge_scroll = None;
                let Some(sel) = m.selection else {
                    return false;
                };
                let held = m.stream_selection;
                let size = self.surface.size();
                // A conversation selection is copied from the conversation's own
                // rows — the ones scrolled off screen too; a screen one from the
                // screen, as before.
                // The moment is let go before anything below takes it again
                // (the confirmation on the tip row writes to it).
                let text = match held {
                    Some(held) => {
                        let text = self.host.block_text(size, &m, &held);
                        drop(m);
                        text
                    }
                    None => {
                        drop(m);
                        self.host.compose(size).selected_text(&sel)
                    }
                };
                if !text.is_empty() {
                    // Confirm on the tip row, the way the right-click `copy` menu
                    // item does — the auto-copy of a drag-release is still a copy,
                    // and it must say so on the gesture itself rather than leave
                    // the person to copy a second time to learn it worked. And it
                    // says WHICH kind of "copied" it was — see `Copied`.
                    self.copy_text(text, t(Msg::CopiedSelection).into_owned());
                }
                return false;
            }
            // One layer at a time: the selection (above), then what is typed,
            // then the turn. Clearing a draft you were still writing is
            // annoying; losing it because you wanted to stop the model is
            // worse, which is why ctrl-c stays `Cancel` and only stops.
            // 中断,然后把排队的话立刻发出去。
            //
            // 面板一直写着有这么一下,只是之前写的是 `esc` —— 而 `esc`
            // 取消之后把它们丢了(底座的 `stand_down` 就是这么定的)。
            //
            // 先收走再取消,顺序是必须的:没等到取消终态就提交,运行时
            // 会答 `Busy`,那正好是把话丢掉的另一种写法。重发在
            // `AgentEvent::Cancelled` 那一臂。
            Action::InterruptAndSend => {
                // `m` 是外层已经拿着的写锁。在这儿再 `moment.write()` 一次是
                // 同一个线程上的第二把写锁 —— 当场死锁。
                // 收走的不是面板上那一串,是逐条的原话:重发要一条是一条,和
                // 回合里插进去时一个样子,而不是拼成一条人没写过的话。
                // A stop with a turn to settle it; on an idle screen there is
                // nothing to take back.
                m.stopping = m.turn_in_flight() || !client.settled();
                if !m.queued.is_empty() {
                    m.resend_withdrawn = true;
                } else {
                    // 没有排队的话,那这一下就是一次普通的停。
                    m.interrupted = true;
                }
                drop(m);
                self.stop_turn(client);
                // `false` 是「不退出」—— `act` 的返回值是 `quit`,不是「管了」。
                return false;
            }
            Action::Escape => {
                // While a turn is in flight, one Escape stops it — no double-tap
                // when there is something running to stop. If the composer is
                // empty, the prompt that was running comes back into it, caret at
                // the end, ready to edit and resend; if you had already started
                // typing something else, that is left exactly as it was, caret
                // where it sat.
                //
                // In flight by either account: this screen's own (`activity`),
                // or the agent's — it says it is working, or something sent to it
                // has not been taken yet. The second is what knows about a turn
                // this screen did not start (`/init`, `/setup`, a member's report
                // waking the lead) and the instant between a send and its
                // `TurnStarted`; without it esc armed a double-tap there.
                let working = m.turn_in_flight() || !client.settled();
                // A `/compact` between turns is all there is to stop. No prompt
                // was running, so none comes back into the composer; its own end
                // says it was stopped.
                if m.compacting_since.is_some() && !working {
                    m.disarm_escape();
                    drop(m);
                    self.stop_turn(client);
                    return false;
                }
                if working {
                    m.disarm_escape();
                    // Marked here, on the key, not on `AgentEvent::Cancelled`: the
                    // kernel cancels a turn for its own reasons too (a mid-turn
                    // model switch reconfigures and cancels), and only a stop the
                    // person asked for is theirs to be told about. The note waits
                    // for the turn to be idle before it draws (see `live::stopped_note`),
                    // so it never overlaps the turn it closes.
                    m.interrupted = true;
                    // What was queued behind the turn stops with it (the
                    // runtime withdraws it) and comes back to the composer once
                    // the cancel lands — see `Moment::withdrawn`. It then takes the
                    // place of the running prompt handed back below: that one is
                    // in the transcript already, the queued lines are nowhere.
                    let queued = !m.queued.is_empty();
                    m.resend_withdrawn = false;
                    m.stopping = true;
                    if m.input.is_empty() && !queued {
                        if let Some(sent) = m.last_sent.as_deref().cloned() {
                            // Back in the field — and, if the model had said
                            // nothing yet, out of the conversation once the turn
                            // is over (`Moment::retract`, `try_retract`).
                            m.retract = Some(crate::moment::Retract {
                                text: sent.clone(),
                                ..Default::default()
                            });
                            m.input = sent;
                            m.caret = m.input.len();
                            m.history_at = None;
                            m.draft.clear();
                        }
                    }
                    drop(m);
                    self.stop_turn(client);
                    return false;
                }
                // Idle. Every step is a double-tap inside `ESC_AGAIN_MS`, and the
                // second tap acts on whatever the field holds now: a field with
                // text clears, an empty one pulls the rewind panel up. So text
                // takes two taps to clear and two more to reach rewind; an empty
                // field takes two to reach rewind.
                if m.escape_again() {
                    m.disarm_escape();
                    if !m.input.is_empty() {
                        m.draft.clear();
                        m.history_at = None;
                        m.input.clear();
                        m.caret = 0;
                        // The line the declined token lived on is gone: a
                        // record keyed to it has nothing left to suppress.
                        *self
                            .mention_declined
                            .lock()
                            .expect("mention declined poisoned") = None;
                        return false;
                    }
                    drop(m);
                    self.toggle_rewind_panel();
                    return false;
                }
                m.arm_escape();
                return false;
            }
            Action::Newline => {
                let at = crate::text::snap(&m.input, m.caret);
                m.input.insert(at, '\n');
                m.caret = at + 1;
                m.history_at = None;
            }
            Action::Redraw => {
                drop(m);
                self.surface.forget();
                return false;
            }
            Action::ToggleFold("reasoning") => {
                drop(m);
                if self.host.toggle_reasoning() {
                    self.host
                        .say_for(t(Msg::ReasoningNotReceived).into_owned(), false, 5_000);
                }
                return false;
            }
            Action::ToggleFold("team") | Action::SetFold("team", _) => {
                m.team_collapsed = match action {
                    Action::SetFold(_, to) => !matches!(to, crate::host::Showing::Open),
                    _ => !m.team_collapsed,
                };
                if m.team_collapsed {
                    m.team_keyboard = false;
                    m.team_cursor = None;
                }
                let message = if m.team_collapsed {
                    Msg::TeamPanelCollapsed
                } else if !crate::modules::team::running(&m) {
                    Msg::TeamPanelEmpty
                } else {
                    Msg::TeamPanelExpanded
                };
                drop(m);
                self.host.say_for(t(message).into_owned(), false, 5_000);
                return false;
            }
            Action::ToggleFold("todo") => {
                m.todo_expanded = !m.todo_expanded;
                m.todo_offset = 0;
                return false;
            }
            Action::SetFold("todo", to) => {
                m.todo_expanded = matches!(to, crate::host::Showing::Open);
                m.todo_offset = 0;
                return false;
            }
            Action::ToggleFold(kind) => {
                drop(m);
                self.host
                    .presentation
                    .write()
                    .expect("presentation poisoned")
                    .toggle(kind);
                return false;
            }
            Action::SetFold(kind, to) => {
                drop(m);
                self.host
                    .presentation
                    .write()
                    .expect("presentation poisoned")
                    .show_as(kind, to);
                return false;
            }
            Action::SetToolOutput(mode) => {
                drop(m);
                self.host
                    .presentation
                    .write()
                    .expect("presentation poisoned")
                    .set_tool_output(mode);
                return false;
            }
            Action::ToggleFolds(kinds) => {
                drop(m);
                self.host
                    .presentation
                    .write()
                    .expect("presentation poisoned")
                    .toggle_many(kinds);
                return false;
            }
        }
        drop(m);
        // Every edit to the line can change what the menu should show.
        self.refresh_menu();
        false
    }

    /// Route one key to the question on screen. Returns `true` to quit.
    ///
    /// Tool approval answers belong to the request shown when the input arrived.
    /// Ordinary questions retain their panel and stream shortcuts.
    fn answer_question(
        &self,
        press: crate::surface::KeyPress,
        approval_at_input: Option<crate::ask::PresentedApproval>,
        approval_seen_at_input: Option<u64>,
    ) -> bool {
        use crate::surface::{Key, Mods};
        let Some((id, page, asked)) = self.host.asks.current_with_id() else {
            return false;
        };
        if asked.is_tool_approval() {
            let declines = matches!(
                (press.key, press.mods),
                (Key::Esc, _) | (Key::Char('c'), Mods::CTRL)
            );
            let step = match approval_at_input.filter(|approval| approval.id == id) {
                Some(approval) => self.host.approval_key(approval, press),
                // A key that lost its receipt cannot pick or confirm an answer,
                // but declining is never consent: it is always one key away.
                // Not when it was pressed over another request, though — that
                // one was declining something else.
                None if declines && approval_seen_at_input.is_none_or(|seen| seen == id) => {
                    self.host.decline_approval(id)
                }
                None => crate::ask::Step::Stay,
            };
            self.deliver_answer(id, step);
            return false;
        }
        if self.panel_mounted() {
            if let Some((id, step)) = self.host.ask_key(press) {
                self.deliver_answer(id, step);
            }
            return false;
        }
        // No panel: the question at the foot of the stream, one at a time. It
        // marks no row, so there is no highlight to trust — enter takes an
        // answer only when there is exactly one to take.
        let question = asked.question;
        let chosen = match (press.key, press.mods) {
            // Esc and ctrl-c decline. Declining is an answer; it is never consent,
            // and it must always be one keystroke away.
            (Key::Esc, _) | (Key::Char('c'), Mods::CTRL) => Some(None),
            (Key::Char(c), _) if c.is_ascii_digit() => {
                crate::ask::nth(&question, c.to_digit(10).unwrap_or(0) as usize).map(Some)
            }
            (Key::Char(c), Mods::NONE) | (Key::Char(c), Mods::SHIFT) => {
                crate::ask::by_prefix(&question, c).map(Some)
            }
            (Key::Enter, _) if question.options.len() == 1 => {
                Some(question.options.first().map(|a| a.value.clone()))
            }
            _ => None,
        };
        if let Some(answer) = chosen {
            self.host
                .asks
                .answer_current(id, page, answer.map(crate::ask::Reply::from));
        }
        false
    }

    /// Send what the panel came to, to the request it was drawing.
    fn deliver_answer(&self, id: u64, step: crate::ask::Step) {
        if let crate::ask::Step::Deliver(replies) = step {
            if let Some(p) = self.host.asks.take_id(id) {
                p.finish(replies);
            }
        }
    }

    /// Whether a question is being drawn as a panel rather than at the foot of the
    /// stream.
    ///
    /// Read off `Moment::asking`, which the host sets only for a mounted panel —
    /// so this is the same question the renderer answered, not a second opinion
    /// about it.
    fn panel_mounted(&self) -> bool {
        self.host
            .moment
            .read()
            .expect("moment poisoned")
            .asking
            .is_some()
    }

    /// What has been typed after the slash, while a command is being named.
    ///
    /// `None` when the line is not a command being typed: no slash, or one with
    /// a free-text argument after it. A command with a closed option set keeps
    /// the menu while its argument is being filtered. One
    /// reader for the two questions that depend on it — what the menu should
    /// list, and whether the return key has been told anything yet — so those
    /// two cannot disagree about what is on the line.
    fn slash_prefix(&self) -> Option<String> {
        let typed = self
            .host
            .moment
            .read()
            .expect("moment poisoned")
            .input
            .clone();
        let rest = typed.strip_prefix('/')?;
        if !rest.is_empty() && !crate::command::looks_like_command(&typed) {
            return None;
        }
        if let Some((name, args)) = rest.split_once(char::is_whitespace) {
            let command = self.host.commands.find(name)?;
            if command.options.is_empty() {
                return None;
            }
            let first = args.split_whitespace().next().unwrap_or("");
            if command
                .options
                .iter()
                .any(|option| option.value.eq_ignore_ascii_case(first))
            {
                return None;
            }
        }
        Some(rest.to_string())
    }

    /// Recompute the slash menu from what is being typed.
    ///
    /// The list's *contents* are a question about commands and this is the row
    /// that owns the composer, so the registry is read here; where the panel is
    /// drawn and which row is lit are the host's. That split is what makes the
    /// menu's cursor survive: this recomputes the items, and the host resets the
    /// cursor to the first of them — the row that was lit a keystroke ago is not
    /// the same command once the list has narrowed.
    fn mention_rows(&self, cwd: &str, query: &str) -> Vec<crate::menu::Item> {
        use atomcode_capabilities::session::SessionManager;
        let kind = *self.mention_kind.lock().expect("mention kind poisoned");
        let mut rows = Vec::new();
        if kind != 2 && kind != 3 {
            rows.extend(paths_under(
                &self.files,
                cwd,
                query,
                self.host.project_dir_name(),
            ));
        }
        if kind == 2 || kind == 3 {
            let mut cache = self
                .session_references
                .lock()
                .expect("session suggestions poisoned");
            if !cache.loading && cache.checked.is_none_or(|t| t.elapsed().as_secs() >= 5) {
                if let Some(dirs) = self.host.dirs.get() {
                    let root = SessionManager::sessions_root(dirs);
                    cache.loading = true;
                    let shared = self.session_references.clone();
                    let wake = self.wake.lock().expect("wake poisoned").clone();
                    std::thread::spawn(move || {
                        let entries = SessionSuggestion::scan(&root);
                        {
                            let mut held = shared.lock().expect("session suggestions poisoned");
                            held.entries = entries;
                            held.checked = Some(std::time::Instant::now());
                            held.loading = false;
                        }
                        if let Some(wake) = wake {
                            let _ = wake.send(Wake::SessionReferences);
                        }
                    });
                }
            }
            let query = query.to_lowercase();
            let current = self.client.session();
            let mut candidates: Vec<_> = cache
                .entries
                .iter()
                .filter(|candidate| {
                    let e = &candidate.entry;
                    (kind == 2 || e.working_dir == std::path::Path::new(cwd))
                        && (e.id != current || e.working_dir != std::path::Path::new(cwd))
                        && format!(
                            "{} {} {} {}",
                            e.name,
                            e.id,
                            e.working_dir.display(),
                            candidate.preview.as_deref().unwrap_or_default()
                        )
                        .to_lowercase()
                        .contains(&query)
                })
                .collect();
            candidates.sort_by_key(|candidate| {
                let e = &candidate.entry;
                (
                    e.working_dir != std::path::Path::new(cwd),
                    std::cmp::Reverse(e.updated_at_ms),
                )
            });
            for candidate in candidates {
                let e = &candidate.entry;
                let label = candidate.label();
                let reference = atomcode_capabilities::session::reference::SessionReference {
                    bucket: e.project_bucket.clone(),
                    id: e.id.clone(),
                };
                rows.push(
                    crate::menu::Item::new(reference.spelling(label), label)
                        .about(format!(
                            "{} · {}",
                            chrono::DateTime::from_timestamp_millis(e.updated_at_ms)
                                .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
                                .unwrap_or_default(),
                            e.working_dir.display()
                        ))
                        .sigil("@"),
                );
            }
        }
        rows
    }

    fn refresh_menu(&self) {
        // Reverse search and history browsing show existing text, not a command
        // being typed. Their rows own the arrows/Enter until the person edits.
        let browsing = {
            let moment = self.host.moment.read().expect("moment poisoned");
            moment.search.is_some() || moment.history_at.is_some()
        };
        let prefix = if browsing { None } else { self.slash_prefix() };
        let skill = if browsing || prefix.is_some() {
            None
        } else {
            let input = self
                .host
                .moment
                .read()
                .expect("moment poisoned")
                .input
                .clone();
            skill_prefix(&input).map(str::to_string)
        };
        let mention_context = prefix.is_none() && skill.is_none();
        // Whether the caret sits on an `@` token the person explicitly
        // dismissed with Esc. Decided BEFORE the menu rows are built: a
        // declined token must yield no rows at all, or the else branch below
        // would plant them as a plain (tabless) menu — the misfire this
        // guards against.
        let mention_declined = if browsing {
            // History temporarily replaces the input and owns the menu.
            false
        } else {
            let m = self.host.moment.read().expect("moment poisoned");
            let mut record = self
                .mention_declined
                .lock()
                .expect("mention declined poisoned");
            *record = record.take().and_then(|(declined_at, mut previous)| {
                let (at, end) =
                    atomcode_capabilities::file_index::detect_at_mention_range(&m.input, m.caret)?;
                let current = m.input.get(at..end)?;
                if at != declined_at || !same_mention_after_edit(&previous, current) {
                    return None;
                }
                // Carry the latest spelling into the next edit.
                if previous != current {
                    previous.clear();
                    previous.push_str(current);
                }
                Some((at, previous))
            });
            record.is_some()
        };
        let menu = match prefix {
            Some(rest) => {
                let (matches, option_filter) = match rest.split_once(char::is_whitespace) {
                    Some((name, args)) => (
                        self.host.commands.find(name).into_iter().collect(),
                        Some(args),
                    ),
                    None => (self.host.commands.matching(&rest), None),
                };
                // The agent's description, for a command that expands its closed
                // set (below): the effort in force marks the ✓ row, and the
                // model's OWN levels are the rows offered. Read only when
                // something on screen actually expands, so the common menus
                // (`/help`, `/compact`) do not clone the description each
                // keystroke.
                let described = matches
                    .iter()
                    .any(|c| !c.options.is_empty() && c.answers_to(&rest))
                    .then(|| self.client.described())
                    .flatten();
                let current_effort = described
                    .as_ref()
                    .and_then(|d| d.reasoning_effort)
                    .map(|level| level.as_str().to_string());
                let mut items: Vec<crate::menu::Item> = Vec::new();
                for c in matches {
                    // A command with a closed set of values, once fully named, is
                    // not one row but one row per value: the menu's own way to
                    // pick an argument, in place of a modal. Most choices
                    // dispatch `{name} {value}`; `/skills` deliberately
                    // completes it with a trailing space so the person can add
                    // the task before sending.
                    if !c.options.is_empty() && (c.answers_to(&rest) || option_filter.is_some()) {
                        // `/effort`'s values are the MODEL's, not a fixed set: a
                        // model with no reasoning control offers only `default`,
                        // a restricted one offers exactly its declared levels.
                        // Until the model has described itself the static set is
                        // the fallback. Any other closed-set command uses its own.
                        let opts = if c.name == "effort" {
                            match described.as_ref() {
                                Some(d) => effort_menu_options(&d.effort_levels),
                                None => c.options.clone(),
                            }
                        } else {
                            c.options.clone()
                        };
                        let fragments: Vec<String> = option_filter
                            .unwrap_or_default()
                            .split_whitespace()
                            .map(str::to_lowercase)
                            .collect();
                        for opt in opts.iter().filter(|opt| {
                            let haystack = format!("{} {}", opt.value, opt.about).to_lowercase();
                            fragments.iter().all(|fragment| haystack.contains(fragment))
                        }) {
                            // Effort's `default` is "leave it to the endpoint",
                            // i.e. no level set — so `default` is the marked row
                            // exactly when nothing is in force.
                            let active = match &current_effort {
                                Some(level) => level == opt.value.as_ref(),
                                None => opt.value == "default",
                            };
                            // The mark goes through the capability table: on a
                            // terminal that draws `✓` as a box, this menu is
                            // where a person reads which level is in force
                            // (`gates/tui-layers.sh`, literal_glyphs).
                            let mark = self.surface.caps().g(crate::caps::Glyph::Ok);
                            items.push(opt.menu_row(&c.name, active, mark));
                        }
                        continue;
                    }
                    // The row's own shape — aliases shown (`session (new)`), what
                    // it takes at the tail — belongs to the command, so `/help`
                    // and the menu cannot disagree about it.
                    items.push(c.menu_row());
                }
                items
            }
            // Not a command being named. It may still be a path being typed
            // after `@` — the same discovery surface the slash menu is, for the
            // other thing people type by name and get wrong. Taking a row puts
            // the path on the line (`complete_path`).
            None if skill.is_some() => {
                let query = skill.as_deref().unwrap_or_default().to_lowercase();
                self.client
                    .described()
                    .map(|description| {
                        description
                            .commands
                            .into_iter()
                            .filter(crate::commands::described_command_is_skill)
                            .filter(|command| {
                                let haystack =
                                    format!("{} {}", command.name, command.summary).to_lowercase();
                                haystack.contains(&query)
                            })
                            .map(|command| {
                                crate::menu::Item::new(format!("${}", command.name), command.name)
                                    .about(command.summary)
                                    .sigil("$")
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            }
            None if browsing || mention_declined => Vec::new(),
            None => {
                let (typed, caret, cwd) = {
                    let m = self.host.moment.read().expect("moment poisoned");
                    (m.input.clone(), m.caret, m.cwd.clone())
                };
                // Where the caret is, not the end of the line: `@` typed in
                // the middle of a sentence is a mention too. The classic
                // screen's rule, from the same place.
                match atomcode_capabilities::file_index::detect_at_mention(&typed, caret) {
                    Some(token) => self.mention_rows(&cwd, &token),
                    None => Vec::new(),
                }
            }
        };
        let is_mention = !mention_declined && {
            let m = self.host.moment.read().expect("moment poisoned");
            !browsing
                && mention_context
                && atomcode_capabilities::file_index::detect_at_mention(&m.input, m.caret).is_some()
        };
        if is_mention {
            let kind = *self.mention_kind.lock().expect("mention kind poisoned");
            let tabs = [
                ("files", t(Msg::MentionFiles)),
                ("sessions", t(Msg::MentionSessions)),
                ("workspace", t(Msg::MentionSessionsWorkspace)),
            ]
            .into_iter()
            .map(|(key, label)| crate::menu::Item::new(format!("@\0mention-filter:{key}"), label))
            .collect();
            let tab = match kind {
                2 => 1,
                3 => 2,
                _ => 0,
            };
            self.host.set_mention_menu(menu, tabs, tab);
        } else {
            self.host.set_menu(menu);
        }
    }

    /// Route one key to the slash menu. Returns `true` to quit.
    ///
    /// Only the keys the list owns come here — [`crate::menu::Slash::owns`] —
    /// and the caller has already asked that. Everything else falls through to
    /// the composer, which is what lets `/com` keep narrowing while the highlight
    /// sits on its first row.
    ///
    /// **Tab completes and enter takes.** Tab puts the lit name on the line so
    /// its argument can be typed; enter takes the lit name, and a
    /// command that needs an argument answers with a panel to pick it from —
    /// which is where the second level of a command comes from, not from this
    /// screen knowing what the arguments are.
    fn slash_menu_key(&self, press: crate::surface::KeyPress, client: &AgentClient) -> bool {
        use crate::surface::Key;
        match press.key {
            Key::Left | Key::Right => {
                let delta = if press.key == Key::Left { -1 } else { 1 };
                if let Some(tab) = self.host.menu_adjacent_tab(delta) {
                    self.complete_path(&tab);
                }
            }
            Key::Up => {
                let _ = self.host.menu_move_by(-1);
            }
            Key::Down => {
                let _ = self.host.menu_move_by(1);
            }
            // Esc puts the list away and leaves what is typed alone. It is not
            // "clear the line" — the slash is still there, and a slash or
            // skill menu comes back on the next keystroke that changes it. An
            // `@` mention menu does NOT come back while the caret stays on the
            // dismissed token (`decline_current_mention`); it asks again once
            // the caret moves to another token.
            Key::Esc => {
                self.decline_current_mention();
                self.host.close_menu();
            }
            Key::Tab => {
                if let Some(name) = self.host.menu_selected() {
                    self.complete_command(&name);
                }
            }
            Key::Enter => {
                // Taken, always, whenever the list is up. The lit row is on
                // screen and says what it would do, and the return key acts on
                // what the screen shows — the same contract the question panel
                // keeps ("a stray return takes what the screen shows it would
                // take, never a hidden default").
                //
                // It used to refuse a bare `/`, on the reasoning that its first
                // row is `cancel-all` and nothing had been aimed at. That was
                // wrong twice over: it made the key *dead* — the list keeps
                // enter, so a refusal is not a fall-through to the composer, it
                // is a keystroke that does nothing at all and is indistinguishable
                // from a freeze — and it invented a rule the rest of this UI does
                // not have. If a row should not be taken, the row should not be
                // offered; a bare `/` offering everything is the list doing its
                // job.
                if let Some(name) = self.host.menu_selected() {
                    return self.take_command(&name, client);
                }
            }
            _ => {}
        }
        false
    }

    /// Take the command on the lit row — what enter and a press on a row share.
    ///
    /// One implementation, so the return key and a click cannot disagree about
    /// what the lit row means. The command is dispatched **by name with no
    /// argument**: what a command wants after its name is the command's own
    /// business. This screen knows how to lay a list out; it does not know that
    /// `/effort` takes a level.
    ///
    /// A description-only match completes the name before dispatch. A command
    /// with a closed set of values also completes: taking its
    /// row opens that set — one row per value — rather than running it bare,
    /// because the pick a person came for is a level below. That is [`complete`]
    /// followed by the menu recomputing into the values, the same as tab. A row
    /// that already names a value (`effort high`, from that expansion) has no
    /// options of its own and runs, which is how the level is chosen.
    ///
    /// [`complete`]: Self::complete_command
    ///
    /// The line is cleared first, because the line is where the *prefix* was —
    /// leaving `/comp` behind a command that just ran is a composer still holding
    /// half a name, and it would recompute the menu from it.
    fn take_command(&self, name: &str, client: &AgentClient) -> bool {
        // A row of the `@` menu is a path, not a command: taking it puts the
        // path on the line (see `complete_path`). Sent as `/{name}` it was
        // answered with 「没有 /@src/ 这条命令」.
        if name.starts_with('@') {
            self.complete_path(name);
            return false;
        }
        if name.starts_with('$') {
            self.complete_skill(name);
            return false;
        }
        // A command with a closed set opens that set; one whose free-text
        // argument is required and has no bare form completes onto the line for
        // the argument to be typed (`/rename `). Both are `complete`, not a bare
        // dispatch that could only answer "needs an argument".
        let command = self.host.commands.find(name);
        let option_owner = name
            .split_once(char::is_whitespace)
            .and_then(|(base, _)| self.host.commands.find(base));
        // A command the person declared as `args: optional` or `args:
        // required` also completes onto the line when the line holds only its
        // name — the person picked it to type an argument, not to run it bare.
        // Distinct from `require_arg`: that flag is about commands the *front
        // end* decides need an argument, this one is about commands the
        // *person* declared do. `Unspecified` (disk silent) and `None` (the
        // command does not take an argument) keep the legacy shape — dispatch
        // bare on the one Enter — which is why the check is on
        // `args_requirement`, not on `require_arg`.
        //
        // "The line holds only the name" means the person picked this command
        // without having typed an argument — the input is a single token, so
        // it may be a prefix (`/ren`) or the full name (`/rename`), but it
        // has nothing after it. If the person has already typed arguments
        // (`/rename hello`), the tokens are two or more and the pick is a
        // dispatch, not a completion.
        let (line_is_bare_pick, description_pick) = {
            let m = self.host.moment.read().expect("moment poisoned");
            let description_pick = command.as_ref().is_some_and(|c| {
                m.input
                    .strip_prefix('/')
                    .filter(|query| !query.contains(char::is_whitespace))
                    .is_some_and(|query| {
                        let query = query.to_lowercase();
                        !c.matches_prefix(&query) && c.matches_description(&query)
                    })
            });
            (
                m.input.trim_start_matches('/').split_whitespace().count() <= 1,
                description_pick,
            )
        };
        // `Required` is routed here the same as `Optional`: the person's
        // first Enter on a required command asks for the argument's slot, and
        // the *dispatch* answers "give me an argument first" only when they
        // submit it still bare (see `Commands::dispatch`'s refusal). Routing
        // Required straight into a bare dispatch would refuse on the first
        // Enter, which is not what a single Enter on the lit row means.
        //
        // The `options.is_empty()` guard keeps the args_requirement branch
        // from hijacking a command with a closed options set — that flow is
        // owned by the existing `!c.options.is_empty()` check below.
        let argument_completion_bare_pick = command.as_ref().is_some_and(|c| {
            c.options.is_empty()
                && line_is_bare_pick
                && matches!(
                    c.args_requirement,
                    atomcode_kernel::agent::ArgsRequirement::Optional
                        | atomcode_kernel::agent::ArgsRequirement::Required
                )
        });
        if description_pick
            || argument_completion_bare_pick
            || command.is_some_and(|c| !c.options.is_empty() || c.require_arg)
            || option_owner.is_some_and(|c| c.require_arg && name != "skills --list")
        {
            self.complete_command(name);
            return false;
        }
        {
            let mut m = self.host.moment.write().expect("moment poisoned");
            m.input.clear();
            m.caret = 0;
            m.history_at = None;
        }
        self.host.close_menu();
        if name == "quit" || name == "exit" {
            return self.act(crate::keymap::Action::Quit, client);
        }
        self.run_typed_command(&format!("/{name}"));
        false
    }

    /// Put a command's name on the line, with a space if it wants an argument.
    ///
    /// The registry is asked rather than the menu: whether `/effort` wants
    /// something after it is a fact about the command, and the menu's label
    /// only *shows* it. A name completed without that space leaves the caret
    /// against the name, which is where a person would type the space
    /// themselves — the difference between a completion and a spell-check.
    fn complete_command(&self, name: &str) {
        if name.starts_with('@') {
            self.complete_path(name);
            return;
        }
        if name.starts_with('$') {
            self.complete_skill(name);
            return;
        }
        let command = self.host.commands.find(name);
        let option_owner = name
            .split_once(char::is_whitespace)
            .and_then(|(base, _)| self.host.commands.find(base));
        // A command whose disk declaration says it wants an argument also gets
        // the trailing space — `optional` and `required` both mean something
        // goes after the name, same as the front end's `takes`. Folding them
        // in keeps the caret where the person expects it after a completion.
        // `None` (the command takes no argument) and `Unspecified` get no
        // trailing space.
        let takes = command.as_ref().is_some_and(|c| {
            c.takes.is_some()
                || matches!(
                    c.args_requirement,
                    atomcode_kernel::agent::ArgsRequirement::Optional
                        | atomcode_kernel::agent::ArgsRequirement::Required
                )
        }) || option_owner.as_ref().is_some_and(|c| c.require_arg);
        let text = if takes {
            format!("/{name} ")
        } else {
            format!("/{name}")
        };
        let mut m = self.host.moment.write().expect("moment poisoned");
        m.caret = text.len();
        m.input = text;
        m.history_at = None;
        drop(m);
        self.refresh_menu();
    }

    /// Record the `@` token at the caret as dismissed: the mention menu stays
    /// away from it until the caret leaves the token (`refresh_menu`).
    fn decline_current_mention(&self) {
        let m = self.host.moment.read().expect("moment poisoned");
        *self
            .mention_declined
            .lock()
            .expect("mention declined poisoned") =
            atomcode_capabilities::file_index::detect_at_mention_range(&m.input, m.caret)
                .and_then(|(at, end)| Some((at, m.input.get(at..end)?.to_string())));
    }

    /// Put a path picked from the `@` menu on the line, in place of the `@…`
    /// being typed.
    ///
    /// The `@` menu shares the slash menu's list and keys, so tab, enter and a
    /// press all land here for its rows. A directory is put on the line with
    /// its separator and the menu recomputes into what is under it — picking a
    /// folder is walking into it, the way the menu's own rows say. A file is
    /// finished: a space after it, so the next word is not taken as more path
    /// and the menu goes away. Nothing is sent — what is typed around the path
    /// is still the message being written.
    fn complete_path(&self, picked: &str) {
        if let Some(kind) = picked.strip_prefix("@\0mention-filter:") {
            *self.mention_kind.lock().expect("mention kind poisoned") = match kind {
                "files" => 1,
                "sessions" => 2,
                "workspace" => 3,
                _ => 0,
            };
            self.refresh_menu();
            return;
        }
        put_path(
            &mut self.host.moment.write().expect("moment poisoned"),
            picked,
        );
        self.refresh_menu();
    }

    /// Replace the leading skill-picker spelling with the canonical `$name`
    /// form and leave room for the task.
    fn complete_skill(&self, picked: &str) {
        let name = picked.trim_start_matches('$');
        let text = format!("${name} ");
        let mut m = self.host.moment.write().expect("moment poisoned");
        m.input = text;
        m.caret = m.input.len();
        m.history_at = None;
        drop(m);
        self.refresh_menu();
    }

    /// Handle a pointer press against the composer's context menu.
    ///
    /// `None` means "this press was not the menu's business" — either nothing
    /// was open, or the press was the right button that opens it. `Some(quit)`
    /// means it was, and the event should not be looked at again: a press on a
    /// menu row is a choice, and a press elsewhere while a menu is up closes it
    /// and is *also* allowed to keep meaning whatever it meant — which is why
    /// `Outside` returns `Some` only after the menu is already closed but lets
    /// the caller decide, by returning `None` for it below.
    fn pointer_in_menu(
        &self,
        click: crate::surface::Click,
        x: u16,
        y: u16,
        client: &AgentClient,
    ) -> Option<bool> {
        use crate::host::ContextClick;
        use crate::surface::Click;
        // A move is not a press. It is the menu following the pointer, not the
        // pointer asking the menu for something — and letting it through here
        // would make a menu pick, and close on, the row the pointer merely
        // crossed on its way somewhere else.
        if matches!(click, Click::Hover) {
            return None;
        }
        // The gesture that opens it is not handled by it.
        if matches!(click, Click::RightPress) {
            self.open_composer_menu(x, y);
            return Some(false);
        }
        // Only a button press can choose or dismiss. A terminal may deliver
        // a release after the right press; treating it as another click makes
        // the menu vanish before the person can use it. Keep drags and wheel
        // packets in the open menu too, rather than acting on the text behind.
        if matches!(
            click,
            Click::Release | Click::Drag | Click::WheelUp | Click::WheelDown
        ) {
            return self.host.context_menu_open().then_some(false);
        }
        let size = self.surface.size();
        match self.host.context_menu_click(x, y, size) {
            ContextClick::NotOpen => None,
            ContextClick::Picked(crate::menu::Step::Picked(value)) => {
                Some(self.run_menu_item(&value, client))
            }
            // Esc would have gone through the keyboard path; a click outside is
            // the same dismissal, and the press still means what it meant.
            ContextClick::Picked(_) | ContextClick::Outside => None,
        }
    }

    /// The menu a right-click opens, and what is in it.
    ///
    /// Where the press landed decides what can be done there. `清空` and `发送`
    /// act on what is being typed, and a press over the conversation is about the
    /// text it landed on — offering them there would be a menu whose items
    /// belong to a box that is not under the pointer. So outside the composer
    /// the menu keeps the one thing that is still true of the press: copying
    /// what is selected. Inside it, the composer also offers editing and sending.
    ///
    /// The press is answered from the last painted frame (`Host::field_rect`)
    /// rather than from a fresh compose: which rect the field had is what was on
    /// screen when the button went down, and re-deriving it here could disagree
    /// with the picture the person was looking at.
    fn open_composer_menu(&self, x: u16, y: u16) {
        // What "copy" will act on, named: a selection is what this menu is
        // about when there is one, and a label that says "全文" over a selection
        // is the menu lying about what the next key press will do.
        let selected = {
            let m = self.host.moment.read().expect("moment poisoned");
            m.selection.is_some_and(|s| !s.is_empty())
        };
        let copy = if selected {
            crate::menu::Item::new("copy", t(Msg::MenuCopySelection))
                .about(t(Msg::MenuCopySelectionAbout))
        } else {
            crate::menu::Item::new("copy", t(Msg::MenuCopyAll)).about(t(Msg::MenuCopyAllAbout))
        };
        let in_composer = self
            .host
            .field_rect()
            .is_some_and(|field| field.contains(x, y));
        let items = if in_composer {
            vec![
                copy,
                crate::menu::Item::new("paste", t(Msg::MenuPaste)).about(t(Msg::MenuPasteAbout)),
                crate::menu::Item::new("newline", t(Msg::MenuNewline))
                    .about(t(Msg::MenuNewlineAbout)),
                crate::menu::Item::new("clear", t(Msg::MenuClear)).about(t(Msg::MenuClearAbout)),
                crate::menu::Item::new("send", t(Msg::MenuSend)).about(t(Msg::MenuSendAbout)),
            ]
        } else {
            // Over the conversation: copy what is selected and paste into the
            // composer — the two a terminal's own menu has, and what people who
            // right-click to paste reach for. Copy names the selection whether
            // or not there is one (`copy-selected`): copying the composer from a
            // press over the conversation would be copying what is not under the
            // pointer.
            let copy = if selected {
                crate::menu::Item::new("copy-selected", t(Msg::MenuCopySelection))
                    .about(t(Msg::MenuCopySelectionAbout))
            } else {
                crate::menu::Item::new("copy-selected", t(Msg::MenuCopy))
                    .about(t(Msg::MenuCopyNothingAbout))
            };
            vec![
                copy,
                crate::menu::Item::new("paste", t(Msg::MenuPaste)).about(t(Msg::MenuPasteAbout)),
            ]
        };
        if in_composer {
            self.host.open_context_menu((x, y), items);
        } else {
            // Over the conversation the menu is about the selection, so it is
            // anchored to the words rather than to the cell: it is placed beside
            // them and follows them as the view scrolls (`open_selection_menu`).
            self.host.open_selection_menu((x, y), items);
        }
    }

    fn run_secret_key(&self, press: crate::surface::KeyPress, client: &AgentClient) {
        // These presentation actions do not edit the draft or answer the
        // waiting process. Resolve the mounted bindings rather than hard-code
        // Ctrl+G, so configured shortcuts retain the same focus semantics.
        match self.keys.resolve(press) {
            Some(action @ (Action::ToggleMouse | Action::CopySelection)) => {
                self.act(action, client);
            }
            Some(Action::AttachImage) => {
                // In a password field Ctrl+V pastes text, never an attachment.
                self.paste_clipboard_text(client);
            }
            _ => {
                self.host.secret_key(press);
            }
        }
    }

    /// Paste the clipboard's text into the focused field: the menu's `粘贴`, the
    /// middle button, and Ctrl+V with no picture to attach. Returns `true` to
    /// quit, as `act` does.
    fn paste_clipboard_text(&self, client: &AgentClient) -> bool {
        // Every paste gesture has the same SSH boundary. Do not read the
        // server clipboard or turn ordinary client-paste guidance into an error.
        if self.surface.remote_clipboard() {
            self.host
                .say(t(Msg::ClipboardRemoteText).into_owned(), false);
            return false;
        }
        let Some(text) = self.surface.clipboard_text().filter(|t| !t.is_empty()) else {
            // A refusal of the gesture, so it belongs on the tip row with the
            // rest of them rather than in the conversation.
            let why = if self.surface.clipboard_unresponsive() {
                Msg::ClipboardUnresponsive
            } else {
                Msg::ClipboardHasNoTextShort
            };
            self.host.say(t(why).into_owned(), true);
            return false;
        };
        if self.host.secret_waiting() {
            let text = zeroize::Zeroizing::new(text);
            self.host.secret_paste(&text);
            return false;
        }
        if self.host.providers_open() {
            let text = zeroize::Zeroizing::new(text);
            self.host.providers_paste(&text);
            return false;
        }
        self.act(Action::Paste(text), client)
    }

    /// Do what a menu item says. Returns `true` to quit.
    ///
    /// A thin adapter over the same [`Action`]s the keys produce — the menu is a
    /// third way to ask for something the keymap already knows how to do, which
    /// is the point of `Action` being the vocabulary all three share. Nothing
    /// here is a second implementation of paste or send.
    fn run_menu_item(&self, value: &str, client: &AgentClient) -> bool {
        match value {
            // Only the selection: with none, say so rather than fall back to the
            // composer's text.
            "copy-selected" => {
                let selected = self
                    .host
                    .moment
                    .read()
                    .expect("moment poisoned")
                    .selection
                    .is_some_and(|s| !s.is_empty());
                if !selected {
                    self.host.say(t(Msg::NothingToCopy).into_owned(), true);
                    return false;
                }
                self.run_menu_item("copy", client)
            }
            "copy" => {
                // A selection first: it is what is on screen and what the menu
                // is about when it exists. The field is the fallback, not the
                // first answer — `复制全文` sent a selection to the clipboard as
                // the composer's contents, which on a right-click over selected
                // text copied the wrong thing entirely.
                let (selected, held) = {
                    let m = self.host.moment.read().expect("moment poisoned");
                    (m.selection.filter(|s| !s.is_empty()), m.stream_selection)
                };
                if let Some(sel) = selected {
                    let size = self.surface.size();
                    // A conversation selection from the conversation's rows,
                    // scrolled-off ones included; a screen one from the screen.
                    let text = match held {
                        Some(held) => {
                            let m = self.host.moment.read().expect("moment poisoned");
                            self.host.block_text(size, &m, &held)
                        }
                        None => self.host.compose(size).selected_text(&sel),
                    };
                    if !text.is_empty() {
                        // The reserved row above the field, not the stream: this
                        // is true of *now*, and a block for it would push the
                        // conversation up a row for a sentence nobody reads
                        // twice.
                        self.copy_text(text, t(Msg::CopiedSelection).into_owned());
                        return false;
                    }
                }
                let text = self
                    .host
                    .moment
                    .read()
                    .expect("moment poisoned")
                    .input
                    .clone();
                if text.is_empty() {
                    // Not an error: a person may open the menu on an empty
                    // composer to see what is there. Say why nothing happened,
                    // and name the thing that was empty — on the tip row, since
                    // nothing happened and nothing belongs in the conversation.
                    self.host.say(
                        if selected.is_some() {
                            t(Msg::SelectionHasNoText)
                        } else {
                            t(Msg::NothingToCopy)
                        }
                        .into_owned(),
                        true,
                    );
                    return false;
                }
                self.copy_text(
                    text,
                    crate::i18n::product::t(crate::i18n::product::Msg::UsageCopied).into_owned(),
                );
                false
            }
            "paste" => self.paste_clipboard_text(client),
            "clear" => self.act(Action::Clear, client),
            "newline" => self.act(Action::Newline, client),
            "send" => self.act(Action::Submit, client),
            _ => false,
        }
    }

    /// Run a slash command and put what it said on the screen.
    ///
    /// On its own task: a command may reconfigure the tree or call a model, and
    /// the loop must keep painting and keep accepting keys while it does.
    fn run_command(&self, line: &str) {
        self.spawn_command(line, false, false, false);
    }

    /// [`Tui::run_command`] for a command the person typed (or picked from the
    /// slash menu): the line goes into the conversation first, so what the
    /// command says has the question it answers above it.
    ///
    /// While a turn runs, the line goes in *with* the answer rather than
    /// before it. The reply is still arriving: an echo put in now and an answer
    /// put in when the command is done (`/status` waits on the account and the
    /// plan, a second or two on a slow network) had the reply's paragraphs
    /// between them — the question above the answer, the answer under someone
    /// else's words. Between turns nothing else writes, so it is echoed at
    /// once, and a slow command shows it was taken.
    fn run_image_skill_command(
        &self,
        line: &str,
        images: &[atomcode_kernel::message::ImageContent],
    ) -> bool {
        if images.is_empty() || !self.host.commands.starts_turn(line) {
            return false;
        }
        let body = line.trim().trim_start_matches('/');
        let (typed, args) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
        // Hidden direct skill names are invocable but absent from the menu's all().
        let visible = self.host.commands.find(typed);
        let canonical = visible
            .as_ref()
            .map(|command| command.name.as_ref())
            .unwrap_or(typed);
        let descriptions = self
            .client
            .described()
            .map(|d| d.commands)
            .unwrap_or_default();
        let is_skill = descriptions
            .iter()
            .any(|desc| desc.name.eq_ignore_ascii_case(canonical) && desc.accepts_images);
        if !is_skill {
            return false;
        }
        self.host.remember_command(line);
        if let Some(dir) = self.host.image_cache() {
            for image in images {
                crate::image_cache::write(&dir, image);
            }
        }
        if self
            .client
            .described()
            .is_some_and(|description| !description.supports_vision)
        {
            self.host.start_recognizing();
        }
        self.client
            .invoke_with_images(canonical, args.trim(), images.to_vec());
        true
    }

    fn run_typed_command(&self, line: &str) {
        self.host.remember_command(line);
        // A successful `/goal <condition>` immediately opens a real turn whose
        // first UserMessage is that same condition. Echoing the slash command as
        // well leaves two full-width input bars for one gesture. Hold this one
        // echo until the command answers: on success the committed UserMessage
        // is the durable, replayable copy; on refusal the command still has to
        // be shown so the error has a visible question above it.
        let command_starts_turn = starts_goal_turn(line) || self.host.commands.starts_turn(line);
        if self.turn_running() {
            self.spawn_command(line, false, true, command_starts_turn);
            return;
        }
        if command_starts_turn {
            self.spawn_command(line, false, true, true);
        } else {
            self.host.echo_command(line);
            self.run_command(line);
        }
    }

    /// Whether a turn is running on this screen right now.
    fn turn_running(&self) -> bool {
        self.host.moment.read().expect("moment poisoned").turn_open
    }

    /// Run a slash command and put what it said on the screen, unless it
    /// succeeded — the gesture behind Shift+Tab. The new mode is already
    /// drawn on the status row, and a line of prose per keypress reads as
    /// news. A refusal still says itself: there the person would otherwise
    /// be left thinking the change had landed.
    fn run_command_quietly(&self, line: &str) {
        self.spawn_command(line, true, false, false);
    }

    /// The one spawn/dispatch/deliver body both callers share; `quiet_success`
    /// folds a success's `Said` into `Quiet` so the success stays off the
    /// screen while a refusal keeps talking. `echo` puts the line itself in the
    /// conversation just before what it said ([`Tui::run_typed_command`]).
    fn spawn_command(
        &self,
        line: &str,
        quiet_success: bool,
        echo: bool,
        command_starts_turn: bool,
    ) {
        let (Some(ctx), Some(keys)) = (
            self.ctx.lock().expect("ctx poisoned").clone(),
            self.wake.lock().expect("wake poisoned").clone(),
        ) else {
            return;
        };
        let commands = self.host.commands.clone();
        let host = self.host.clone();
        let line = line.to_string();
        tokio::spawn(async move {
            // Catalog dispatch only queues Invoke and returns Quiet. Its
            // asynchronous answer is handled by on_event; successful turn
            // acknowledgements belong to the transcript's durable facts.
            let outcome = match commands.dispatch(&line, &ctx).await {
                crate::command::Outcome::Said(_) if quiet_success => crate::command::Outcome::Quiet,
                other => other,
            };
            if echo
                && !(command_starts_turn
                    && matches!(
                        &outcome,
                        crate::command::Outcome::Said(_) | crate::command::Outcome::Quiet
                    ))
            {
                host.echo_command(&line);
            }
            deliver(&host, &keys, outcome);
        });
    }

    /// Run what the far end asked for, and tell it what happened.
    ///
    /// Through the same dispatcher a typed line goes through: a command that
    /// behaved differently depending on who asked would be a second
    /// implementation of every command on the list.
    fn run_remotely(&self, line: &str) {
        let (Some(ctx), Some(keys)) = (
            self.ctx.lock().expect("ctx poisoned").clone(),
            self.wake.lock().expect("wake poisoned").clone(),
        ) else {
            return;
        };
        // Whoever asked is also where the answer goes: no seam, no far end,
        // and nothing to answer.
        let Some(remote) = ctx.service::<RemoteSvc>() else {
            return;
        };
        let display = format!("/{}", line.trim().trim_start_matches('/'));
        let command = match crate::remote::asked(line) {
            crate::remote::Asked::Nothing => return,
            crate::remote::Asked::Refused => {
                // Only to the end that asked. Nothing happened here, and a
                // line on this screen about it would be noise about somebody
                // else's mistake.
                remote.said(format!("{display}\n{}", crate::remote::refusal()));
                return;
            }
            crate::remote::Asked::Run(command) => command,
        };
        // Said on this screen too: the person at the keyboard should know the
        // far end did something, rather than watch an answer appear under a
        // question they never asked. In the conversation and not on the tip
        // row — the tip row fades, and somebody who looked away has to be able
        // to look back and see what the other end did.
        self.host
            .said(t(Msg::RemoteRan { command: &display }).into_owned(), false);
        let commands = self.host.commands.clone();
        let host = self.host.clone();
        tokio::spawn(async move {
            let outcome = commands.dispatch(&command, &ctx).await;
            // A remote reader cannot see the local settings panel. Return its
            // data as text without opening a modal on the desktop keyboard.
            let outcome = if matches!(outcome, crate::command::Outcome::Do(Action::OpenStatus)) {
                let client = ctx.service::<AgentClientSvc>();
                if let Some(client) = client {
                    if let Some(control) = client.control() {
                        let title = host.moment.read().expect("moment poisoned").title.clone();
                        let session = client.root();
                        let page = crate::settings::gather_status(
                            control.clone(),
                            session.clone(),
                            client.described(),
                            title,
                        )
                        .await;
                        let mut text = crate::modules::settings::status_text(&page);
                        if let Ok(HostReply::Autonomy {
                            running: Some(running),
                        }) = control.call(HostCommand::Autonomy { session }).await
                        {
                            text.push_str("\n\n");
                            text.push_str(&t(Msg::StatusAutonomyLine {
                                what: &running.what,
                                round: running.round,
                                took: &crate::text::spoken_duration(running.elapsed_secs),
                            }));
                        }
                        crate::command::Outcome::Said(text)
                    } else {
                        crate::command::Outcome::Refused(crate::remote::refusal())
                    }
                } else {
                    crate::command::Outcome::Refused(crate::remote::refusal())
                }
            } else {
                outcome
            };
            // Back to whoever asked, before `deliver` consumes it. A modal or
            // an action has nothing to send: what they do shows up in the
            // session's own facts, which the far end is already watching.
            if let crate::command::Outcome::Said(text) | crate::command::Outcome::Refused(text) =
                &outcome
            {
                remote.said(format!("{display}\n{text}"));
            }
            deliver(&host, &keys, outcome);
        });
    }

    /// A modal closed. Whatever it was picking, the picking is done here so a
    /// modal never needs the tree, the agent or the loop.
    fn chose(&self, chosen: Option<String>) {
        let Some(value) = chosen else { return };
        let Some(ctx) = self.ctx.lock().expect("ctx poisoned").clone() else {
            return;
        };
        let keys = self.wake.lock().expect("wake poisoned").clone();
        let host = self.host.clone();
        // A pick is expressed as a command, so a modal and a typed command
        // reach the same implementation — the same rule keys already follow.
        let Some(keys) = keys else { return };
        tokio::spawn(async move {
            let outcome = host.commands.dispatch(&value, &ctx).await;
            deliver(&host, &keys, outcome);
        });
    }
}

/// A TUI-only password field: no kernel question, tool parameter or session fact.
#[async_trait]
pub trait SecretInput: Send + Sync {
    async fn read(&self, prompt: &str) -> Option<zeroize::Zeroizing<String>>;
}
plexus_service!(SecretInputSvc => dyn SecretInput, "tui-secret-input", Seam, "Host-only masked input that is never recorded as a conversation fact");
struct ScreenSecretInput {
    host: Arc<Host>,
    repaint: Arc<dyn Repaint>,
}
struct SecretFlight {
    host: Arc<Host>,
    repaint: Arc<dyn Repaint>,
    id: u64,
}
impl Drop for SecretFlight {
    fn drop(&mut self) {
        self.host.refuse_owned_secret(self.id);
        self.repaint.now();
    }
}
#[async_trait]
impl SecretInput for ScreenSecretInput {
    async fn read(&self, prompt: &str) -> Option<zeroize::Zeroizing<String>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let id = self.host.try_ask_protected_secret(prompt, tx)?;
        let _flight = SecretFlight {
            host: self.host.clone(),
            repaint: self.repaint.clone(),
            id,
        };
        self.repaint.now();
        rx.await.ok().flatten()
    }
}

/// Ask for a frame.
///
/// The loop paints when something wakes it, and everything that wakes it today
/// is either a key or the connection. Work that changes what is on screen from
/// somewhere else — a login being polled behind a modal, a file being watched —
/// has nothing to ring, and its change sits there unpainted until the next
/// keystroke.
///
/// A seam rather than the wake channel itself: what is outside the loop needs
/// to say "this changed", not to reach into how the loop is built.
pub trait Repaint: Send + Sync {
    fn now(&self);
}

/// The screen's own: the same slot the loop fills when it starts.
///
/// Holding the slot rather than a sender is what lets this be provided when the
/// row mounts, which is when a capability map can see it. Before the loop is
/// up, asking for a frame does nothing — which is the honest answer: there is
/// no frame yet, and the first one is owed anyway.
struct Waker(Arc<Tui>);

impl Repaint for Waker {
    fn now(&self) {
        let sender = self.0.wake.lock().expect("wake poisoned").clone();
        if let Some(sender) = sender {
            let _ = sender.send(Wake::Fact);
        }
    }
}

/// Said by whatever is running an MCP action outside the loop.
///
/// The sign-in is the one that needs it: it opens a browser and waits on a
/// network, and which of those it is waiting on is the one thing the panel
/// cannot work out for itself — the row it drew knows the action's name and
/// nothing more. A panel that cannot tell those apart reads the same whether
/// the trip is working or wedged.
pub trait McpPhase: Send + Sync {
    /// The step the running action has got to, in the panel's own words.
    /// Ignored when nothing is running: there is then nowhere to put it.
    fn at(&self, phase: String);
}

/// The screen's own: the panel lives in its `Moment`.
struct Phases(Arc<Host>);

impl McpPhase for Phases {
    fn at(&self, phase: String) {
        self.0.mcp_phase(phase);
    }
}

/// Do what a command answered with.
///
/// One implementation for the two ways a command is reached — typed, and picked
/// out of a modal — because they drifted: the picked path handled `Said` and
/// `Refused` and **dropped the rest**, so a modal whose pick opened another
/// modal did nothing at all, silently. A wizard's last step is exactly that
/// shape, which is how this was found.
/// What to say when the clipboard gave nothing. On HarmonyOS there is no
/// clipboard this process can read at all — so "the clipboard is empty" would
/// send the person off to copy the picture again; say what works instead
/// (`/paste <path>`). Elsewhere, `otherwise`.
fn no_clipboard_picture(otherwise: Msg<'static>, remote: bool) -> Msg<'static> {
    if remote {
        Msg::ClipboardRemoteImage
    } else if cfg!(any(target_env = "ohos", target_os = "android")) {
        Msg::ClipboardImageUnsupportedHere
    } else {
        otherwise
    }
}

/// Whether a typed command will become `/goal`'s first real user turn.
///
/// Control and query forms answer in place and therefore keep their ordinary
/// command echo. Only a condition opens the duplicate `UserMessage` bar.
fn starts_goal_turn(line: &str) -> bool {
    let line = line.trim();
    let Some(body) = line.strip_prefix('/') else {
        return false;
    };
    let (name, args) = body
        .split_once(char::is_whitespace)
        .map(|(name, args)| (name, args.trim()))
        .unwrap_or((body, ""));
    if name != "goal" || args.is_empty() {
        return false;
    }
    if args == "questions"
        || args == "report"
        || args == "recheck"
        || args.split_whitespace().next() == Some("answer")
    {
        return false;
    }
    !matches!(
        args,
        "stop"
            | "off"
            | "clear"
            | "cancel"
            | "reset"
            | "none"
            | "pause"
            | "status"
            | "state"
            | "progress"
            | "状态" // i18n-exempt: user-typed alias, not shown
            | "help"
            | "?"
            | "-h"
            | "--help"
    )
}

fn deliver(
    host: &Arc<crate::host::Host>,
    keys: &mpsc::UnboundedSender<Wake>,
    outcome: crate::command::Outcome,
) {
    let said = match outcome {
        crate::command::Outcome::Said(text) => Some((text, false)),
        crate::command::Outcome::Refused(why) => Some((why, true)),
        crate::command::Outcome::Quiet => None,
        crate::command::Outcome::Open(modal) => {
            let keys2 = keys.clone();
            host.overlays.open(
                modal,
                Box::new(move |chosen| {
                    let _ = keys2.send(Wake::Chose(chosen));
                }),
            );
            let _ = keys.send(Wake::Fact);
            None
        }
        crate::command::Outcome::Do(action) => {
            // A command and a key share one implementation, so this is the same
            // path a keystroke takes.
            let _ = keys.send(Wake::Act(action));
            None
        }
    };
    if let Some((text, refused)) = said {
        let mut stream = host.stream.write().expect("stream poisoned");
        let mut w = stream.writer("commands");
        w.emit(
            crate::block::Coord::default(),
            Arc::new(crate::content::CommandSaid { text, refused }),
        );
        drop(stream);
        let _ = keys.send(Wake::Fact);
    }
}

fn goal_stage_notice(
    previous: Option<&atomcode_host_api::Running>,
    current: &atomcode_host_api::Running,
) -> Option<String> {
    use atomcode_host_api::GoalStage;
    if current.kind != "goal" {
        return None;
    }
    let stage = current.goal_stage?;
    if previous.is_some_and(|old| {
        old.goal_stage == Some(stage)
            && (stage != GoalStage::Continuing || old.round == current.round)
    }) {
        return None;
    }
    Some(match stage {
        GoalStage::Working => return None,
        GoalStage::Evaluating => t(Msg::GoalStageEvaluating).into_owned(),
        GoalStage::Continuing => t(Msg::GoalStageContinuing {
            detail: current.goal_detail.as_deref().unwrap_or("/goal report"),
        })
        .into_owned(),
        GoalStage::Recovering => t(Msg::GoalStageRecovering).into_owned(),
        GoalStage::Paused => t(Msg::GoalStagePaused {
            detail: current.paused.as_deref().unwrap_or("/goal report"),
        })
        .into_owned(),
    })
}

/// Phase notices are local presentation, never synthetic conversation input.
fn took_goal_progress(
    host: &crate::host::Host,
    session: &str,
    running: Option<atomcode_host_api::Running>,
) -> bool {
    let notice = {
        let m = host.moment.read().expect("moment poisoned");
        running
            .as_ref()
            .filter(|_| m.viewing == session)
            .and_then(|current| {
                goal_stage_notice(m.autonomy_samples.get(session).map(|(old, _)| old), current)
            })
    };
    let changed = took_autonomy(&host.moment, session, running);
    if let Some(detail) = notice {
        host.stream
            .write()
            .expect("stream poisoned")
            .writer("commands")
            .emit(
                crate::block::Coord::default(),
                Arc::new(crate::content::NoticeBlock { detail }),
            );
        return true;
    }
    changed
}

/// Take the host's word for what a session is doing on its own.
///
/// A separate function because the loop it is called from cannot be reached
/// from a criterion, and "did the screen keep what the host pushed" is exactly
/// the thing worth asserting. Returns whether anything moved.
///
/// Background samples are retained for view restoration, but a member's news
/// must not overwrite the lead's visible status line.
pub fn took_autonomy(
    moment: &std::sync::RwLock<crate::moment::Moment>,
    session: &str,
    running: Option<atomcode_host_api::Running>,
) -> bool {
    let mut m = moment.write().expect("moment poisoned");
    // Preserve background samples too: a paused/ended member must not keep
    // advancing its old clock when the reader returns to it. Identical samples
    // leave their receipt unchanged so duplicate announcements cannot reset time.
    let clock_changed = match running.as_ref() {
        Some(progress)
            if m.autonomy_samples
                .get(session)
                .is_some_and(|(old, _)| old == progress) =>
        {
            false
        }
        Some(progress) => {
            let now = m.now;
            m.autonomy_samples
                .insert(session.to_owned(), (progress.clone(), now));
            true
        }
        None => m.autonomy_samples.remove(session).is_some(),
    };
    if m.viewing != session && m.lead != session {
        return false;
    }
    if m.autonomy == running {
        return clock_changed && m.viewing == session;
    }
    m.autonomy = running;
    true
}

/// Say that a goal ended, in the conversation the person is looking at.
///
/// Only into the conversation *on screen*: the stream is the viewed session's,
/// and a line about another session's goal would be in the wrong place. The
/// lead's, ending while a member is on screen, is held and said when the lead
/// is back ([`flush_held_goal_end`]); any other session's is dropped. Returns
/// whether anything was said.
pub fn took_goal_end(
    host: &crate::host::Host,
    session: &str,
    condition: String,
    met: bool,
    summary: Option<atomcode_host_api::Running>,
) -> bool {
    let usage = match &summary {
        Some(summary) => summary.usage.clone(),
        None => host
            .moment
            .read()
            .expect("moment poisoned")
            .autonomy_samples
            .get(session)
            .and_then(|(running, _)| running.usage.clone()),
    };
    let elapsed_ms = {
        let mut m = host.moment.write().expect("moment poisoned");
        let elapsed_ms = summary
            .as_ref()
            .map(|s| s.elapsed_secs.saturating_mul(1000))
            .or_else(|| m.goal_elapsed_ms(session));
        if m.viewing != session {
            if m.lead == session {
                m.held_goal_end = Some(crate::moment::HeldGoalEnd {
                    session: session.to_string(),
                    condition,
                    met,
                    elapsed_ms,
                    usage,
                });
            }
            return false;
        }
        elapsed_ms
    };
    say_goal_end(host, condition, met, elapsed_ms, usage);
    true
}

/// Say a goal end that was held for the session now on screen. Returns whether
/// anything was said.
pub fn flush_held_goal_end(host: &crate::host::Host) -> bool {
    let held = {
        let mut m = host.moment.write().expect("moment poisoned");
        match &m.held_goal_end {
            Some(end) if end.session == m.viewing => m.held_goal_end.take(),
            _ => None,
        }
    };
    match held {
        Some(end) => {
            say_goal_end(host, end.condition, end.met, end.elapsed_ms, end.usage);
            true
        }
        None => false,
    }
}

fn say_goal_end(
    host: &crate::host::Host,
    condition: String,
    met: bool,
    elapsed_ms: Option<u64>,
    usage: Option<atomcode_host_api::TokenTotals>,
) {
    let mut stream = host.stream.write().expect("stream poisoned");
    stream.writer("commands").emit(
        crate::block::Coord::default(),
        Arc::new(crate::content::GoalEndedBlock {
            condition,
            met,
            elapsed_ms,
            usage,
        }),
    );
}

/// Take the host's word for how much this session may do without asking.
///
/// [`took_autonomy`]'s twin, and split out for the same reason: the loop it is
/// called from cannot be reached from a criterion, and "did the screen keep
/// what the host pushed" is exactly the thing worth asserting. Returns whether
/// anything moved.
///
/// News about a session nobody is looking at is dropped on the same terms: a
/// member switching its own mode must not relabel the lead's status row.
pub fn took_mode(
    moment: &std::sync::RwLock<crate::moment::Moment>,
    session: &str,
    mode: Option<atomcode_host_api::Mode>,
) -> bool {
    let mut m = moment.write().expect("moment poisoned");
    if m.viewing != session && m.lead != session {
        return false;
    }
    if m.mode == mode {
        return false;
    }
    m.mode = mode;
    true
}

/// What a stop that handed its prompt back owes the conversation.
#[derive(Debug, PartialEq, Eq)]
enum RetractDecision {
    /// The turn's end is not in the log yet.
    Wait,
    /// Leave the turn standing.
    Keep,
    /// Take this turn back.
    Take(u64),
}

/// Whether the stopped `turn` is one to take back: the last turn in the log,
/// over, stopped by the person, opened by exactly the words handed back
/// (`sent`), and with nothing from the model in it.
///
/// "Nothing from the model" is nothing a person could have read: no reply, no
/// tool that started, no question, and no streamed text cut short. A reply that
/// was all thinking still counts as nothing — thinking is folded away on this
/// screen, so what the person saw was their own line and a spinner. Anything
/// more, and the turn is theirs to keep or `/undo` themselves: they may be
/// stopping *because* of what it said.
fn retract_decision(
    events: &[atomcode_kernel::session::LoggedEvent],
    turn: u64,
    sent: &str,
) -> RetractDecision {
    use atomcode_kernel::session::SessionEvent as E;
    let ended = events
        .iter()
        .any(|logged| matches!(logged.event, E::TurnEnd { turn: t, .. } if t == turn));
    if !ended {
        return RetractDecision::Wait;
    }
    let last_turn = events
        .iter()
        .filter_map(|logged| match logged.event {
            E::TurnStart { turn } => Some(turn),
            _ => None,
        })
        .max();
    if last_turn != Some(turn) {
        return RetractDecision::Keep;
    }
    let mut prompts = 0;
    let mut same_words = false;
    let mut interrupted = false;
    for logged in events.iter().filter(|logged| logged.event.turn() == turn) {
        match &logged.event {
            E::UserMessage { text, .. } => {
                prompts += 1;
                // The words, without the `!` commands that rode along with
                // them: those are in the logged message and never in what was
                // sent from the composer.
                same_words = crate::shell::split_context(text).1.trim() == sent.trim();
            }
            E::Interrupted { .. } => interrupted = true,
            E::PartialReply { text, .. } if text.trim().is_empty() => {}
            E::AssistantMessage { .. }
            | E::PartialReply { .. }
            | E::ToolStarted { .. }
            | E::ToolResultLogged { .. }
            | E::Asked { .. }
            | E::Rewound { .. } => return RetractDecision::Keep,
            _ => {}
        }
    }
    if prompts == 1 && same_words && interrupted {
        RetractDecision::Take(turn)
    } else {
        RetractDecision::Keep
    }
}

/// Take the host's guess at what might be said next. Returns whether anything
/// moved.
///
/// A separate function for the reason [`took_autonomy`] is one: the loop it is
/// called from cannot be reached from a criterion, and every rule about when a
/// guess may be kept is worth stating on its own.
///
/// **Refused while somebody is typing**, and not merely undrawn: kept, it would
/// surface the moment they cleared the line — a sentence appearing in front of
/// a person who just decided not to say anything reads as the screen having
/// thought of it for them.
pub fn took_suggestion(
    moment: &std::sync::RwLock<crate::moment::Moment>,
    session: &str,
    text: &str,
) -> bool {
    let mut m = moment.write().expect("moment poisoned");
    // A guess sampled in one session must not be offered in another.
    if m.viewing != session && m.lead != session {
        return false;
    }
    if !m.input.is_empty() || m.turn_started.is_some() {
        return false;
    }
    let text = crate::text::one_line(text);
    if text.is_empty() || m.suggestion.as_deref() == Some(text.as_str()) {
        return false;
    }
    m.suggestion = Some(text);
    true
}

/// PageUp / PageDown, unmodified: the keys that page the conversation and that
/// a question on screen never answers with.
fn pages_the_conversation(press: crate::surface::KeyPress) -> bool {
    use crate::surface::{Key, Mods};
    press.mods == Mods::NONE && matches!(press.key, Key::PageUp | Key::PageDown)
}

/// Editing gestures that dismiss a suggestion when the field is already empty.
/// Inserting text creates a draft and hides the suggestion through rendering.
fn dismisses_suggestion(action: &Action) -> bool {
    matches!(
        action,
        Action::Backspace
            | Action::DeleteForward
            | Action::DeleteWord
            | Action::DeleteToStart
            | Action::DeleteToEnd
            | Action::Clear
            | Action::CaretLeft
            | Action::CaretWordLeft
            | Action::CaretHome
            | Action::CaretEnd
            | Action::CaretUp
            | Action::CaretDown
    )
}

/// Take the guess at what to say next into an empty field, if there is one.
///
/// This handles only the empty-line guess. Non-empty input is completed by
/// `accept_ghost`, which both right-arrow and plain Tab use.
///
/// The one place that writes it, so `→` and Tab cannot come to mean two
/// different things.
///
/// Taken only where it is drawn (`modules::input::suggested`): idle, and not
/// while a secret is being typed. A guess not on screen is not one to insert —
/// Tab mid-turn put invisible words into the field, and with Tab as the mode
/// key it swallowed the key press as well.
fn take_suggestion(m: &mut crate::moment::Moment) -> bool {
    if !m.input.is_empty() || m.activity != crate::moment::Activity::Idle || m.secret.is_some() {
        return false;
    }
    let Some(words) = m.suggestion.take().filter(|words| !words.trim().is_empty()) else {
        return false;
    };
    m.input = words;
    m.caret = m.input.len();
    true
}

/// Take the ghost into the field, if the caret is at the end and there is one.
///
/// `true` when it took something, which is the caller's cue that right meant
/// "accept" rather than "move".
fn accept_ghost(m: &mut crate::moment::Moment) -> bool {
    if m.secret.is_some() {
        return false;
    }
    // An empty field with a guess on it: right takes the guess. The history
    // ghost below never fires here — it answers with the rest of a line that
    // starts with what is typed, and nothing is typed — so the two cannot both
    // claim the key.
    if m.input.is_empty() {
        return take_suggestion(m);
    }
    if m.caret != m.input.len() {
        return false;
    }
    let Some(rest) = m.completion().map(str::to_string) else {
        return false;
    };
    m.input.push_str(&rest);
    m.caret = m.input.len();
    true
}

/// Back one entry in the history, stashing the draft on the way in.
fn recall_back(m: &mut crate::moment::Moment) {
    if m.history.is_empty() {
        return;
    }
    let at = match m.history_at {
        None => {
            m.draft = m.input.clone();
            m.history.len() - 1
        }
        Some(0) => return, // already at the oldest; going further is nowhere
        Some(i) => i - 1,
    };
    m.history_at = Some(at);
    m.input = m.history[at].clone();
    m.caret = 0;
    m.disarm_quit();
}

/// Forward one entry, and out the far side to the draft that was set aside.
fn recall_forward(m: &mut crate::moment::Moment) {
    let Some(at) = m.history_at else {
        return; // already composing; there is nothing newer than now
    };
    if at + 1 < m.history.len() {
        m.history_at = Some(at + 1);
        m.input = m.history[at + 1].clone();
        m.caret = 0;
    } else {
        m.history_at = None;
        m.input = std::mem::take(&mut m.draft);
        m.caret = m.input.len();
    }
}

/// 前台替一个后台会话答的那一下没送到时，屏幕上说的那句（设计 §7）。
///
/// `Busy` 带着宿主已经说好的原因（挂着的已经不是这个问题了）；`NotFound` 是那个会话
/// 已经不在后台了；别的照宿主的拒绝原样说。
fn bg_answer_failure(error: atomcode_host_api::HostError) -> String {
    match error {
        atomcode_host_api::HostError::Busy { reason } => reason,
        atomcode_host_api::HostError::NotFound => t(Msg::BgAnswerGone).into_owned(),
        other => crate::commands::refusal(other),
    }
}

/// 把一个后台会话的问询放上屏幕时说清是谁在问。
///
/// 没有这一句，人在自己那段对话底下看到一个「允许写文件吗」会以为是自己触发的。
/// 记在 `from_background` 上而不是 `question.asker`：后者是成员的名字，面板会把它
/// 套成「来自成员 …」；原来的问者（那个会话自己的成员）留着，面板画在后面。
fn as_background_question(mut asked: crate::ask::Asked, who: String) -> crate::ask::Asked {
    asked.from_background = Some(who);
    asked
}

/// 屏幕是不是刚刚变得能接一条后台问询（`Host::bg_question_ready`：没有别的问询在等、
/// 输入框空）—— 判边沿不判电平：每帧都判，只有从不能到能的那一下才轮到后台的问询
/// （设计 §6）。不论是怎么变的：键、鼠标、流尾兜底、收回、发出或清掉输入框里的字。
fn became_ready(was: bool, is: bool) -> bool {
    !was && is
}

/// The address a click on `link` may open, or `None` for one it must not.
///
/// Web addresses only. A link is text the model wrote, and opening is a single
/// click with no question asked, so the one kind that cannot do anything on
/// this machine is the only kind taken: a `file://` link to a `.command` or an
/// `.app` would run it, and any other scheme is some application's command.
/// Those stay what they were before — OSC 8 for a terminal that opens links on
/// its own gesture. A control byte refuses it outright, the same guard the OSC 8
/// writer keeps (`ansi::write_line`).
fn link_to_open(link: &str) -> Option<String> {
    let lower = link.to_ascii_lowercase();
    let web = lower.starts_with("https://") || lower.starts_with("http://");
    let has_host = link
        .split_once("://")
        .is_some_and(|(_, rest)| !rest.is_empty());
    let clean = !link.chars().any(char::is_control);
    (web && has_host && clean).then(|| link.to_string())
}

/// Whether a picture attached to this conversation has somewhere to go. `Err` is
/// the reason it does not, phrased for the person.
///
/// A picture reaches ANY mounted model: a vision model takes the bytes, and a
/// text-only one has them turned into a caption by the runtime's VL preprocessor
/// — a configured `vision_preprocessor_provider`, or the one `/codingplan`
/// auto-detects from the managed model list (the "default vision"). The paste is
/// therefore not refused for a text-only model the way it once was: whether the
/// caption succeeded, or there was no VL helper to make one, is the turn's
/// business, reported on send (the runtime clears the images and says so rather
/// than dropping them silently). Deciding it here — before the runtime is even
/// consulted — is what wrongly refused a text-only model that DID have a helper.
///
/// The one thing still refused is no model at all: a picture with no destination
/// whatsoever is not sent by omission.
fn images_reach_the_model(client: &AgentClient) -> Result<(), String> {
    match client.described() {
        Some(_) => Ok(()),
        None => Err(t(Msg::ModelUnknownForImages).into_owned()),
    }
}

/// Pasted text is arbitrary bytes from somewhere else, and this crate has one
/// place that decides what those bytes are allowed to become — see
/// [`crate::text`]. Kept as a name here because the *policy* is the paste
/// policy: a newline is content, and the composer breaks rows on it.
fn sanitize_paste(text: &str) -> String {
    crate::text::for_buffer(text)
}

fn single_arrow_scroll_enabled() -> bool {
    crate::ansi::alternate_scroll_enabled() || crate::browser_terminal::detected()
}

/// Whether a run of ↑/↓ that reached the composer scrolls the conversation
/// rather than walking the input history.
///
/// With the mouse handed back, a terminal can send wheel motion as arrows.
/// Browser terminals and HiShell can send a single arrow for a wheel event.
/// PageUp/PageDown always page the conversation.
fn arrows_scroll(
    mouse_held: bool,
    wheel_may_send_arrows: bool,
    single_arrow_scroll: bool,
    would_scroll: bool,
) -> bool {
    !mouse_held && (wheel_may_send_arrows || single_arrow_scroll) && would_scroll
}

fn input_wake(input: Input, approval: Option<ApprovalInput>) -> Wake {
    match approval {
        Some(receipt) => Wake::InputOverApproval(input, receipt),
        None => Wake::Input(input),
    }
}

/// Read the terminal, gathering keystroke bursts that are really a paste.
///
/// **Why this is not just a loop over events.** A terminal without bracketed
/// paste — Windows Terminal on an older conhost, PuTTY, a few others — replays
/// a paste as the keystrokes it would have taken to type it. Every newline in
/// it is the Enter key, and Enter in the composer sends. Pasting twenty lines
/// there sent twenty messages, one per line, and nothing about that is
/// recoverable once it has happened.
///
/// So characters that arrive too fast to have been typed are held and asked
/// about together (`crate::surface::is_paste_burst`). The window is 4ms, an
/// order of magnitude under the gap between two characters a person types and
/// an order above the gap inside a replayed paste — see
/// [`crate::surface::BURST_PENDING`] for why the direction of that error
/// matters.
///
/// **The original events are held, not the characters**, and replayed
/// unchanged when the run turns out not to be a paste. Rebuilding a key event
/// from its character would be a second answer to what a keystroke is, sitting
/// next to `from_crossterm` and free to disagree with it.
async fn read_input(
    wake: mpsc::UnboundedSender<Wake>,
    handed_back: impl Fn() -> bool + Send + 'static,
    presented_approval: impl Fn() -> Option<ApprovalInput> + Send + 'static,
) {
    let events = crate::terminal_modes::input_records(
        crossterm::event::EventStream::new(),
        crate::terminal_modes::ensure_input,
    );
    pump_terminal_input(events, wake, handed_back, presented_approval).await;
}

/// Keep read/mode failures visible and stop accepting input after the first one.
async fn pump_terminal_input<S>(
    events: S,
    wake: mpsc::UnboundedSender<Wake>,
    handed_back: impl Fn() -> bool,
    presented_approval: impl Fn() -> Option<ApprovalInput>,
) where
    S: futures::Stream<Item = std::io::Result<crossterm::event::Event>>,
{
    use futures::StreamExt;
    let errors = wake.clone();
    let events = events
        .take_while(move |result| {
            if let Err(error) = result {
                let _ = errors.send(Wake::TerminalInputFailed(error.to_string()));
            }
            futures::future::ready(result.is_ok())
        })
        .filter_map(|result| futures::future::ready(result.ok()));
    futures::pin_mut!(events);
    pump_input(
        events,
        wake.clone(),
        handed_back,
        single_arrow_scroll_enabled(),
        presented_approval,
    )
    .await;
    let _ = wake.send(Wake::Closed);
}

#[cfg(test)]
#[tokio::test]
async fn terminal_input_failure_is_reported_and_never_followed_by_more_text() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let (wake, mut received) = mpsc::unbounded_channel();
    let events = futures::stream::iter(vec![
        Err(std::io::Error::other("console mode refused")),
        Ok(Event::Key(KeyEvent::new(
            KeyCode::Char('#'),
            KeyModifiers::NONE,
        ))),
    ]);
    pump_terminal_input(events, wake, || false, || None).await;
    assert!(
        matches!(received.recv().await, Some(Wake::TerminalInputFailed(message)) if message.contains("console mode refused"))
    );
    assert!(matches!(received.recv().await, Some(Wake::Closed)));
    assert!(received.try_recv().is_err());
}

/// [`read_input`] over any stream of terminal events.
///
/// Split from the reader so the gathering can be judged: the terminal's own
/// stream needs a tty, and what is worth judging here is not that crossterm
/// reads — it is the timing decision, and a judgement that cannot supply the
/// timing judges nothing. Everything above is one line of plumbing.
async fn pump_input<S>(
    events: S,
    wake: mpsc::UnboundedSender<Wake>,
    handed_back: impl Fn() -> bool,
    single_arrow_scroll: bool,
    presented_approval: impl Fn() -> Option<ApprovalInput>,
) where
    S: futures::Stream<Item = crossterm::event::Event> + Unpin,
{
    use futures::StreamExt;
    // Windows sends releases between presses. They carry no input, but letting
    // them reach the gatherer ends each burst before its newline can join it.
    // Filter inside the stream so releases neither split nor extend the timeout.
    let events = events.filter(|event| {
        futures::future::ready(!matches!(event,
            crossterm::event::Event::Key(key)
                if key.kind == crossterm::event::KeyEventKind::Release
        ))
    });
    // Sample before burst detection can defer a key past a frame boundary.
    let events = events.map(|event| (event, presented_approval()));
    futures::pin_mut!(events);
    let forward = |event, approval| -> bool {
        match crate::surface::from_crossterm(event) {
            Some(input) => wake.send(input_wake(input, approval)).is_ok(),
            // Not an event this screen has a use for; the reader lives on.
            None => true,
        }
    };
    // The event that ended a run (the key after a burst of arrows, the one
    // after a replayed paste) goes round again, through every check above —
    // forwarded straight on, a reversed wheel's first arrow was one ↑ into the
    // composer, and a paste's first character was a keystroke.
    let mut next_up = None;
    let mut paste_continuation = false;
    loop {
        // Reaching the allocation cap is not a paste boundary. Carry its
        // classification until a real quiet gap or a non-text event arrives.
        if paste_continuation && next_up.is_none() {
            match tokio::time::timeout(crate::surface::BURST_ACTIVE, events.next()).await {
                Ok(Some(event)) => next_up = Some(event),
                Ok(None) => break,
                Err(_) => {
                    paste_continuation = false;
                    continue;
                }
            }
        }
        let (event, approval) = match next_up.take() {
            Some(event) => event,
            None => match events.next().await {
                Some(event) => event,
                None => break,
            },
        };
        let approval_id = approval.map(|receipt| receipt.presentation.id);
        // **The wheel, turned into arrow keys by the terminal.** With the
        // pointer handed back, iTerm2 ("scroll wheel sends arrow keys when in
        // alternate screen mode", on by default) and Terminal.app send the
        // wheel as ↑/↓ — and ↑ at the top of the composer is history recall,
        // so every notch put an old prompt in the box. The bytes are a real
        // key's; what tells them apart is the timing: a notch is several of the
        // same arrow in one write, where a person's key repeat is 30ms apart at
        // its fastest. Gathered only while the pointer is the terminal's —
        // with it ours the wheel is a mouse event, and an arrow is a key and
        // pays no wait.
        if let Some(up) = crate::surface::bare_arrow(&event).filter(|_| handed_back()) {
            paste_continuation = false;
            let mut n = 1usize;
            let mut after = None;
            loop {
                match tokio::time::timeout(crate::surface::BURST_PENDING, events.next()).await {
                    Ok(Some(next))
                        if next.1.map(|receipt| receipt.presentation.id) == approval_id
                            && crate::surface::bare_arrow(&next.0) == Some(up) =>
                    {
                        n += 1;
                    }
                    Ok(Some(next)) => {
                        after = Some(next);
                        break;
                    }
                    _ => break,
                }
            }
            // Browser terminals and HiShell can send isolated wheel arrows.
            // Ctrl+P/Ctrl+N remain unambiguous history keys in those terminals.
            let sent = if n == 1 && !single_arrow_scroll {
                forward(event, approval)
            } else {
                wake.send(input_wake(Input::ArrowBurst { up, n }, approval))
                    .is_ok()
            };
            if !sent {
                break;
            }
            next_up = after;
            continue;
        }
        let Some(first) = crate::surface::burst_char(&event) else {
            paste_continuation = false;
            if !forward(event, approval) {
                break;
            }
            continue;
        };
        let mut held = vec![(first, event, approval)];
        let mut after = None;
        // The wider window opens only once a second character has confirmed
        // there is something to bridge: until then a lone keystroke must not
        // pay for the paste case.
        let mut confirmed = paste_continuation;
        while held.len() < crate::surface::BURST_CAP {
            let window = if confirmed {
                crate::surface::BURST_ACTIVE
            } else {
                crate::surface::BURST_PENDING
            };
            let Ok(next) = tokio::time::timeout(window, events.next()).await else {
                break; // quiet: whatever this was, it is over
            };
            let Some(next) = next else { break };
            match crate::surface::burst_char(&next.0)
                .filter(|_| next.1.map(|receipt| receipt.presentation.id) == approval_id)
            {
                Some(c) => {
                    held.push((c, next.0, next.1));
                    confirmed = true;
                }
                None => {
                    after = Some(next);
                    break;
                }
            }
        }
        let chars: Vec<char> = held.iter().map(|(c, _, _)| *c).collect();
        let capped = held.len() == crate::surface::BURST_CAP;
        let sent = if paste_continuation || capped || crate::surface::is_paste_burst(&chars) {
            wake.send(Wake::Input(Input::Paste(chars.into_iter().collect())))
                .is_ok()
        } else {
            held.into_iter()
                .all(|(_, event, receipt)| forward(event, receipt))
        };
        if !sent {
            break;
        }
        paste_continuation = capped && after.is_none();
        next_up = after;
    }
}

/// How often a drag held at the conversation's edge scrolls it by a row.
const EDGE_SCROLL_EVERY: std::time::Duration = std::time::Duration::from_millis(50);

/// How long the mouse notices stay on the tip row: long enough to read the
/// keys in them, short enough that they are gone before they are furniture.
const MOUSE_NOTICE_MS: u64 = 5_000;
/// How often tmux is asked again whether the mouse may be ours.
const TMUX_MOUSE_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

// ---- the rows -----------------------------------------------------------

/// Assemble an EMPTY screen over a surface: the registries, the layout, the
/// keymap, the event loop — and no panels.
///
/// The panels come from rows (`crate::rows`). That is the difference between a
/// UI that *has* a plugin registry and a UI that *is* assembled from plugins:
/// this function no longer knows that a status bar exists.
pub fn assemble(surface: Arc<dyn Surface>) -> (Arc<Host>, Tui) {
    let mods = Arc::new(Modules::new());
    let host = Arc::new(Host::new(mods, default_layout()));
    // Empty: the bindings come from a row, the way the panels and the commands
    // do (`tui-keys-default`). A screen assembled here has the slot, not the
    // contents.
    let keys = Arc::new(Keys::new());
    (
        host.clone(),
        Tui {
            mcp_read: Mutex::new(None),
            client: Arc::new(AgentClient::default()),
            host,
            keys,
            surface,
            ctx: Mutex::new(None),
            wake: Mutex::new(None),
            allowance_checked: Mutex::new(None),
            allowance_generation: Arc::new(AtomicU64::new(0)),
            failed_generation: Arc::new(AtomicU64::new(0)),
            allowance_figures_generation: Arc::new(AtomicU64::new(0)),
            allowance_asks_out: Arc::new(AtomicU64::new(0)),
            allowance_nudged: Arc::new(AtomicBool::new(false)),
            reasoning_hinted: AtomicBool::new(false),
            usage_checked: Mutex::new(None),
            usage_asks_out: Arc::new(AtomicU64::new(0)),
            usage_generation: Arc::new(AtomicU64::new(0)),
            asks_ledger: Mutex::new(crate::ask::Ledger::default()),
            history_asked: Mutex::new(false),
            files: Mutex::new(None),
            mention_kind: Mutex::new(0),
            mention_declined: Mutex::new(None),
            session_references: Arc::new(Mutex::new(SessionSuggestions::default())),
            pressed_at: Mutex::new(None),
            scroll_drag: Mutex::new(None),
            copy_worker: Mutex::new(None),
            person_turn: Mutex::new(None),
            turn_began: Mutex::new(None),
            away_this_turn: std::sync::atomic::AtomicBool::new(false),
            last_reply: Mutex::new(String::new()),
            recaps: Arc::default(),
            recap_task: Mutex::new(None),
            focused: std::sync::atomic::AtomicBool::new(true),
            extend_on_release: Mutex::new(None),
            click_streak: Mutex::new(None),
            members: Arc::new(Roster::default()),
            named: Mutex::new(None),
            image_files: Mutex::new(Vec::new()),
            opener: Arc::new(atomcode_capabilities::tools::LocalOpener),
            presses: Arc::default(),
            probes: Arc::default(),
            last_added: Mutex::new(None),
            pending_background_switch: Mutex::new(None),
            background_switching: AtomicU64::new(0),
            background_switch_requests: AtomicU64::new(0),
        },
    )
}

pub struct TuiUiPlugin;

#[async_trait]
impl Plugin for TuiUiPlugin {
    fn name(&self) -> &'static str {
        "ui-tui2"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["surface"]
    }
    fn provides(&self) -> &'static [&'static str] {
        // It owns the screen. The registries it provides are filled by other
        // rows — this row supplies the slots, not the contents. The agent is not
        // among them: it is in the host's App (`docs/adr/0022` §3).
        &[
            "ui",
            "tui-agent-client",
            "tui-modules",
            "tui-rasters",
            "tui-commands",
            "tui-keys",
            "tui-layout",
            // Both are provided by this row and were not declared: the roster
            // in `apply`, the repaint seam once the loop exists. An undeclared
            // provide is invisible to the capability map, which is what the
            // launcher's audit is for.
            "tui-team-roster",
            "tui-repaint",
            "tui-secret-input",
            "tui-mcp-phase",
        ]
    }
    fn description(&self) -> &'static str {
        "a full-screen terminal UI assembled from module rows"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        // Validate screen policy and reject stale panel knobs such as mascot.
        let row: Row = if config.is_null() {
            Row::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        // A hard dependency, declared in `inject`, so the surface row is always
        // mounted first. The terminal is a row like any other — not a fallback
        // baked in here, which is what made a headless tree quietly grab the
        // tty and fail on a machine with no terminal at all.
        let surface = ctx.require::<SurfaceSvc>().map_err(|e| e.to_string())?;
        let (host, tui) = assemble(surface);
        host.moment.write().expect("moment poisoned").scrollbar_mode = row.scrollbar;
        host.moment.write().expect("moment poisoned").clip_diff = !row.wrap_diff;
        host.moment
            .write()
            .expect("moment poisoned")
            .festive_preview = row.festive;
        let _ = ctx
            .provide::<ModulesSvc>(host.modules.clone())
            .map_err(|e| e.to_string())?;
        let _ = ctx
            .provide::<RastersSvc>(host.rasters.clone())
            .map_err(|e| e.to_string())?;
        let _ = ctx
            .provide::<CommandsSvc>(host.commands.clone())
            .map_err(|e| e.to_string())?;
        let _ = ctx
            .provide::<LayoutSvc>(host.layout.clone())
            .map_err(|e| e.to_string())?;
        let _ = ctx
            .provide::<KeysSvc>(tui.keys.clone())
            .map_err(|e| e.to_string())?;
        let _ = ctx
            .provide::<AgentClientSvc>(tui.client.clone())
            .map_err(|e| e.to_string())?;
        // The same roster the screen keeps, handed to the tree so `/agents` can
        // list a member the team panel no longer has a row for.
        let _ = ctx
            .provide::<TeamRosterSvc>(tui.members.clone())
            .map_err(|e| e.to_string())?;
        // A sign-in runs outside the loop and takes minutes; what it has got to
        // goes onto the panel it was started from.
        let _ = ctx
            .provide::<McpPhaseSvc>(Arc::new(Phases(host.clone())) as Arc<dyn McpPhase>)
            .map_err(|e| e.to_string())?;
        let tui = Arc::new(tui);
        let _ = ctx
            .provide::<crate::update::ProgressDisplaySvc>(Arc::new(UpgradeProgressDisplay {
                tui: Arc::downgrade(&tui),
                block: Mutex::new(None),
            }))
            .map_err(|e| e.to_string())?;
        // The seam anything outside the loop asks for a frame through. Provided
        // here, with the screen itself behind it, so the slot is full from the
        // moment this row mounts; what it rings is filled in when the loop
        // starts.
        let _ = ctx
            .provide::<RepaintSvc>(Arc::new(Waker(tui.clone())) as Arc<dyn Repaint>)
            .map_err(|e| e.to_string())?;
        let _ = ctx
            .provide::<SecretInputSvc>(Arc::new(ScreenSecretInput {
                host: tui.host.clone(),
                repaint: Arc::new(Waker(tui.clone())),
            }) as Arc<dyn SecretInput>)
            .map_err(|e| e.to_string())?;
        let _ = ctx.provide::<UiSvc>(tui).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// The real terminal, as a row.
pub struct TerminalSurfacePlugin;

/// `theme = "auto" | "dark" | "light"`.
///
/// `auto` asks the terminal for its background colour and follows the answer.
/// The other two are the escape hatch for a terminal that does not answer, or
/// answers wrongly through tmux or ssh.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SurfaceRow {
    #[serde(default)]
    theme: Option<String>,
    /// Report the pointer, so a tool call folds when clicked. Costs the
    /// terminal's own click-drag selection, which every terminal gives back
    /// under a modifier (Option on macOS, Shift elsewhere).
    #[serde(default = "yes")]
    mouse: bool,
    /// What the terminal can do, when this build knows better than detection
    /// does. All three optional; anything left out is detected as before.
    ///
    /// For a fleet: an image whose `TERM` says `xterm` on emulators that do
    /// 24-bit colour states it once here rather than exporting a variable on
    /// every machine. `ATOMCODE_ASCII`/`ATOMCODE_UNICODE` remain, and still win —
    /// they are the per-session escape hatch in either direction, and a person on
    /// one bad terminal must be able to override the tree they share.
    #[serde(default)]
    unicode: Option<bool>,
    #[serde(default)]
    colors: Option<String>,
    #[serde(default)]
    cell_background: Option<bool>,
}

fn yes() -> bool {
    true
}

/// The configured palette (`None` means "ask the terminal"), and whether to
/// report the pointer.
fn surface_row(
    config: &Value,
) -> Result<(Option<crate::theme::Theme>, bool, crate::caps::Overrides), String> {
    let row: SurfaceRow = if config.is_null() {
        SurfaceRow {
            theme: None,
            mouse: true,
            unicode: None,
            colors: None,
            cell_background: None,
        }
    } else {
        serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
    };
    let colors = match row.colors.as_deref() {
        None => None,
        Some("none") => Some(crate::caps::Colors::None),
        Some("16") => Some(crate::caps::Colors::Ansi16),
        Some("256") => Some(crate::caps::Colors::Ansi256),
        Some("true") => Some(crate::caps::Colors::True),
        Some(other) => return Err(format!("colors `{other}` is not none, 16, 256 or true")),
    };
    let overrides = crate::caps::Overrides {
        unicode: row.unicode,
        colors,
        cell_background: row.cell_background,
    };
    let mouse = row.mouse && !std::env::var("ATOMCODE_NO_MOUSE").is_ok_and(|v| v != "0");
    let theme = crate::theme::forced(row.theme.as_deref())?;
    Ok((theme, mouse, overrides))
}

#[async_trait]
impl Plugin for TerminalSurfacePlugin {
    fn name(&self) -> &'static str {
        "surface-terminal"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["surface"]
    }
    fn description(&self) -> &'static str {
        "the terminal, full screen, restored on the way out"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let (theme, mouse, overrides) = surface_row(config)?;
        let term = Terminal::enter(theme, mouse, overrides)
            .map_err(|e| format!("cannot take the terminal: {e}"))?;
        let _ = ctx
            .provide::<SurfaceSvc>(Arc::new(term))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Mount a headless surface instead of the terminal. The row that makes the
/// whole UI testable without a tty.
pub struct HeadlessSurfacePlugin;

#[derive(Debug, Deserialize)]
struct SizeRow {
    #[serde(default = "default_w")]
    width: u16,
    #[serde(default = "default_h")]
    height: u16,
}
fn default_w() -> u16 {
    80
}
fn default_h() -> u16 {
    24
}

#[async_trait]
impl Plugin for HeadlessSurfacePlugin {
    fn name(&self) -> &'static str {
        "surface-headless"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["surface"]
    }
    fn description(&self) -> &'static str {
        "paint into memory and keep every frame; no tty"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let row: SizeRow = if config.is_null() {
            SizeRow {
                width: 80,
                height: 24,
            }
        } else {
            serde_json::from_value(config.clone()).map_err(|e| format!("bad config: {e}"))?
        };
        let _ = ctx
            .provide::<SurfaceSvc>(Headless::new(row.width, row.height))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod clock_tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// The machine slept: the monotonic clock barely moved, the date did.
    #[test]
    fn the_date_is_right_after_the_machine_has_slept() {
        static WALL: AtomicU64 = AtomicU64::new(1_000);
        const NIGHT: u64 = 8 * 60 * 60 * 1000;
        let clock = super::Clock {
            started: std::time::Instant::now(),
            wall: || Some(WALL.load(Ordering::Relaxed)),
        };
        let mut moment = crate::moment::Moment::default();
        clock.stamp(&mut moment);
        assert_eq!(moment.unix_ms, Some(1_000));
        WALL.fetch_add(NIGHT, Ordering::Relaxed);
        clock.stamp(&mut moment);
        assert_eq!(moment.unix_ms, Some(1_000 + NIGHT));
        assert!(moment.now.as_millis() < NIGHT, "the screen's own count");
    }
}

#[cfg(test)]
mod effort_menu_tests {
    use super::effort_menu_options;

    #[test]
    fn a_model_with_no_reasoning_control_offers_only_default() {
        // Empty levels — the description of a model that cannot reason — is the
        // whole point of reading them off the model: the menu collapses to the
        // one row that means "leave it to the endpoint".
        let opts = effort_menu_options(&[]);
        let values: Vec<&str> = opts.iter().map(|o| o.value.as_ref()).collect();
        assert_eq!(values, ["default"], "only `default`: {values:?}");
    }

    #[test]
    fn a_restricted_model_offers_exactly_its_levels_then_default() {
        // The model's OWN set, in its order, with `default` appended — not the
        // full ladder. A model that supports `low`/`high` must not offer
        // `medium`/`xhigh`/`max`.
        let opts = effort_menu_options(&["low".to_string(), "high".to_string()]);
        let values: Vec<&str> = opts.iter().map(|o| o.value.as_ref()).collect();
        assert_eq!(values, ["low", "high", "default"], "{values:?}");
    }
}

#[cfg(test)]
mod surface_row_tests {
    use super::surface_row;

    /// `[ui] mouse = false` hands the pointer back to the terminal, so click-drag
    /// does the terminal's own selection. `false && env` is false whatever the
    /// `ATOMCODE_NO_MOUSE` override is, so this does not read the environment.
    #[test]
    fn mouse_off_hands_the_pointer_back_to_the_terminal() {
        let (_, on, _) =
            surface_row(&serde_json::json!({ "mouse": false })).expect("mouse=false parses");
        assert!(!on, "mouse=false must hand the pointer back");
        // A realistic surface config (theme + mouse together) still parses, and
        // its unknown-field guard does not choke on the pair.
        let (_, on, _) = surface_row(&serde_json::json!({ "theme": "dark", "mouse": false }))
            .expect("theme + mouse parse");
        assert!(!on);
    }
}

#[cfg(test)]
mod history_tests {
    use super::arrows_scroll;

    /// With the mouse handed back, arrows the wheel may have sent scroll.
    /// HarmonyOS contributes grouped and isolated alternate-scroll arrows;
    /// input history has the explicit Ctrl+P/Ctrl+N keys. With the mouse held,
    /// arrows always remain keys.
    #[test]
    fn arrows_scroll_only_where_the_wheel_can_send_them() {
        assert!(arrows_scroll(false, true, false, true), "mouse handed back");
        assert!(
            arrows_scroll(false, false, true, true),
            "HarmonyOS alternate-scroll burst"
        );
        assert!(
            !arrows_scroll(false, false, false, true),
            "no mouse and no alternate-scroll"
        );
        assert!(!arrows_scroll(true, true, false, true), "mouse held");
        assert!(
            !arrows_scroll(false, true, false, false),
            "the caret had somewhere to go"
        );
    }

    use super::{accept_ghost, recall_back, recall_forward};
    use crate::moment::Moment;

    fn said(entries: &[&str], typing: &str) -> Moment {
        let mut m = Moment::default();
        m.history = std::sync::Arc::new(entries.iter().map(|s| s.to_string()).collect());
        m.input = typing.to_string();
        m.caret = m.input.len();
        m
    }

    /// Right at the end of the line takes the suggestion; everywhere else it is
    /// still a caret move. A key that sometimes eats the caret gesture without
    /// saying so is worse than no suggestion.
    #[test]
    fn right_takes_the_ghost_only_at_the_end_of_the_line() {
        let mut m = said(&["cargo test", "cargo nextest run"], "cargo ");
        assert!(accept_ghost(&mut m), "there is one to take");
        assert_eq!(m.input, "cargo nextest run");
        assert_eq!(m.caret, m.input.len());

        // Nothing left: right goes back to being a caret move.
        assert!(!accept_ghost(&mut m));

        // Mid-line, right moves rather than completing.
        let mut m = said(&["cargo nextest run"], "cargo ");
        m.caret = 2;
        assert!(!accept_ghost(&mut m));
        assert_eq!(m.input, "cargo ");

        // While arrowing the history the field already shows an entry.
        let mut m = said(&["cargo nextest run"], "cargo ");
        m.history_at = Some(0);
        assert!(!accept_ghost(&mut m));
    }

    #[test]
    fn hidden_or_dismissed_history_cannot_be_inserted_by_a_completion_key() {
        let mut m = said(&["你好"], "你");
        m.secret = Some(crate::secret::Asking::default());
        assert!(!accept_ghost(&mut m));
        assert_eq!(m.input, "你");
        m.secret = None;
        m.completion_held = true;
        assert!(!accept_ghost(&mut m));
        m.completion_held = false;
        assert!(accept_ghost(&mut m));
        assert_eq!(m.input, "你好");
        assert_eq!(m.caret, "你好".len());
    }

    #[test]
    fn arrowing_back_walks_what_was_said_newest_first() {
        let mut m = said(&["first", "second", "third"], "");
        recall_back(&mut m);
        assert_eq!(m.input, "third");
        assert_eq!(m.history_at, Some(2));
        assert!(m.notice.is_none());
        recall_back(&mut m);
        assert_eq!(m.input, "second");
        recall_back(&mut m);
        assert_eq!(m.input, "first");
        recall_back(&mut m);
        assert_eq!(m.input, "first", "the oldest is the end of the road");
        assert_eq!(
            m.caret, 0,
            "a recalled entry starts before its first letter"
        );
    }

    #[test]
    fn the_draft_is_set_aside_and_given_back() {
        // The thing a history that loses your half-written message gets wrong.
        let mut m = said(&["old"], "half a thought");
        recall_back(&mut m);
        assert_eq!(m.input, "old");
        assert_eq!(m.caret, 0, "history opens at its start");
        recall_forward(&mut m);
        assert_eq!(m.input, "half a thought", "the draft came back");
        assert_eq!(m.history_at, None, "and we are composing again");
        assert_eq!(m.caret, m.input.len(), "the draft resumes at its end");
    }

    #[test]
    fn forward_from_a_draft_does_nothing_because_there_is_nothing_newer() {
        let mut m = said(&["old"], "mine");
        recall_forward(&mut m);
        assert_eq!(m.input, "mine");
        assert_eq!(m.history_at, None);
    }

    #[test]
    fn an_empty_history_is_not_a_special_case_anyone_has_to_handle() {
        let mut m = said(&[], "mine");
        recall_back(&mut m);
        recall_forward(&mut m);
        assert_eq!(m.input, "mine");
    }
}

#[cfg(test)]
mod retract_tests {
    use super::{retract_decision, RetractDecision};
    use atomcode_kernel::event::StopReason;
    use atomcode_kernel::session::{LoggedEvent, SessionEvent as E};

    fn log(events: Vec<E>) -> Vec<LoggedEvent> {
        events
            .into_iter()
            .enumerate()
            .map(|(seq, event)| LoggedEvent {
                seq: seq as u64 + 1,
                at: 0,
                event,
            })
            .collect()
    }

    fn said(turn: u64, text: &str) -> E {
        E::UserMessage {
            turn,
            text: text.into(),
            images: Vec::new(),
        }
    }

    fn end(turn: u64) -> E {
        E::TurnEnd {
            turn,
            stop: StopReason::Cancelled,
            error: None,
        }
    }

    fn stopped(turn: u64) -> E {
        E::Interrupted {
            turn,
            undone: false,
        }
    }

    fn partial(turn: u64, text: &str, reasoning: &str) -> E {
        E::PartialReply {
            turn,
            round: 1,
            text: text.into(),
            reasoning: reasoning.into(),
        }
    }

    /// The screenshot: `你好`, stopped before a word came back. Taken back.
    #[test]
    fn a_prompt_stopped_before_any_answer_is_taken_back() {
        let events = log(vec![
            E::TurnStart { turn: 3 },
            said(3, "你好"),
            stopped(3),
            end(3),
        ]);
        assert_eq!(
            retract_decision(&events, 3, "你好"),
            RetractDecision::Take(3)
        );

        // Thinking is folded away on this screen: a turn that only thought
        // showed the person nothing of the model's.
        let events = log(vec![
            E::TurnStart { turn: 3 },
            said(3, "你好"),
            partial(3, "", "用户在打招呼"),
            stopped(3),
            end(3),
        ]);
        assert_eq!(
            retract_decision(&events, 3, "你好"),
            RetractDecision::Take(3)
        );
    }

    #[test]
    fn typing_bang_in_an_empty_draft_adds_the_shell_separator() {
        use crate::keymap::Action;

        let (host, tui) = super::assemble(crate::surface::Headless::new(80, 24));
        tui.act(Action::Insert('!'), &tui.client);
        {
            let moment = host.moment.read().unwrap();
            assert_eq!(moment.input, "! ");
            assert_eq!(moment.caret, 2);
        }
        for c in "ls".chars() {
            tui.act(Action::Insert(c), &tui.client);
        }
        {
            let moment = host.moment.read().unwrap();
            assert_eq!(crate::shell::asks_for_shell(&moment.input), Some("ls"));
        }
        tui.act(Action::Clear, &tui.client);
        tui.act(Action::Insert('a'), &tui.client);
        tui.act(Action::Insert('!'), &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "a!");
    }

    /// A message that carried a `!` command is logged with the command in front
    /// of the words; it is still the message that was sent, and still taken back.
    #[test]
    fn a_prompt_that_carried_a_shell_command_is_still_taken_back() {
        let carried = format!("{}\n\n你好", crate::shell::as_context("rm -rf a.html", ""));
        let events = log(vec![
            E::TurnStart { turn: 3 },
            said(3, &carried),
            stopped(3),
            end(3),
        ]);
        assert_eq!(
            retract_decision(&events, 3, "你好"),
            RetractDecision::Take(3)
        );
    }

    /// Once the model said something, the turn is the person's to keep.
    #[test]
    fn a_turn_the_model_answered_in_is_kept() {
        let events = log(vec![
            E::TurnStart { turn: 3 },
            said(3, "你好"),
            partial(3, "你好!有什么", ""),
            stopped(3),
            end(3),
        ]);
        assert_eq!(retract_decision(&events, 3, "你好"), RetractDecision::Keep);
    }

    /// Only once the turn's end is in the log, only the last turn, only the
    /// words handed back, and only a stop the person made.
    #[test]
    fn it_waits_for_the_end_and_takes_nothing_it_cannot_account_for() {
        let open = log(vec![E::TurnStart { turn: 3 }, said(3, "你好")]);
        assert_eq!(retract_decision(&open, 3, "你好"), RetractDecision::Wait);

        let later = log(vec![
            E::TurnStart { turn: 3 },
            said(3, "你好"),
            stopped(3),
            end(3),
            E::TurnStart { turn: 4 },
            said(4, "你好"),
        ]);
        assert_eq!(retract_decision(&later, 3, "你好"), RetractDecision::Keep);

        let other_words = log(vec![
            E::TurnStart { turn: 3 },
            said(3, "别的"),
            stopped(3),
            end(3),
        ]);
        assert_eq!(
            retract_decision(&other_words, 3, "你好"),
            RetractDecision::Keep
        );

        let not_a_stop = log(vec![E::TurnStart { turn: 3 }, said(3, "你好"), end(3)]);
        assert_eq!(
            retract_decision(&not_a_stop, 3, "你好"),
            RetractDecision::Keep
        );

        // A steer added a second line to the turn: not one prompt to hand back.
        let steered = log(vec![
            E::TurnStart { turn: 3 },
            said(3, "你好"),
            said(3, "再补一句"),
            stopped(3),
            end(3),
        ]);
        assert_eq!(
            retract_decision(&steered, 3, "再补一句"),
            RetractDecision::Keep
        );
    }
}

#[cfg(test)]
mod suggestion_tests {
    use super::{accept_ghost, take_suggestion, took_suggestion};
    use crate::moment::Moment;
    use std::sync::RwLock;

    fn idle(session: &str) -> RwLock<Moment> {
        RwLock::new(Moment {
            lead: session.into(),
            viewing: session.into(),
            ..Moment::default()
        })
    }

    #[test]
    fn a_guess_returns_when_the_draft_is_erased() {
        use crate::keymap::Action;

        let (host, tui) = super::assemble(crate::surface::Headless::new(80, 24));
        host.modules
            .add_view(std::sync::Arc::new(crate::module::Mounted::<
                crate::modules::input::Input,
            >::new()))
            .unwrap();
        let guess = "Review the login change";
        assert!(took_suggestion(&host.moment, "", guess));
        let composer = || {
            host.compose((80, 24))
                .part("input")
                .unwrap()
                .lines
                .iter()
                .map(|line| line.plain())
                .collect::<Vec<_>>()
                .join("\n")
        };

        assert!(composer().contains(guess));
        for (edit, erase) in [
            (Action::Insert('字'), Action::Backspace),
            (Action::Paste("draft".into()), Action::Clear),
        ] {
            tui.act(edit, &tui.client);
            assert!(!composer().contains(guess));

            tui.act(erase, &tui.client);
            assert!(host.moment.read().unwrap().input.is_empty());
            assert!(composer().contains(guess));
        }
    }

    /// A turn that stopped to wait for work it started — a member, a background
    /// review — is woken by that work's result; the composer does not tell the
    /// person to continue it.
    #[test]
    fn no_offer_to_continue_while_work_this_conversation_started_is_running() {
        use atomcode_kernel::event::{AgentEvent, StopReason};
        use atomcode_kernel::session::{Committed, SessionEvent};
        use atomcode_kernel::tool::ToolCall;

        let (host, tui) = super::assemble(crate::surface::Headless::new(100, 24));
        tui.client.follow("lead");
        {
            let mut m = host.moment.write().unwrap();
            m.lead = "lead".into();
            m.viewing = "lead".into();
            m.members = vec![crate::moment::MemberNow {
                activity: crate::moment::Activity::Working,
                session: "lead/reviewer".into(),
                ..Default::default()
            }];
        }
        let facts = [
            SessionEvent::AssistantMessage {
                turn: 1,
                round: 0,
                text: String::new(),
                reasoning: String::new(),
                tool_calls: vec![ToolCall {
                    id: "todo-1".into(),
                    name: "todowrite".into(),
                    arguments: r#"{"todos":[{"content":"add tests","status":"pending"}]}"#.into(),
                }],
                reasoning_blocks: Vec::new(),
                meta: None,
            },
            SessionEvent::ToolResultLogged {
                turn: 1,
                round: 0,
                call_id: "todo-1".into(),
                content: "ok".into(),
                is_error: false,
                images: Vec::new(),
            },
            SessionEvent::TurnEnd {
                turn: 1,
                stop: StopReason::Stopped,
                error: None,
            },
        ];
        for (index, event) in facts.into_iter().enumerate() {
            tui.on_event(AgentEvent::Fact(Box::new(Committed {
                session: "lead".into(),
                seq: index as u64 + 1,
                at: 0,
                event,
            })));
        }
        host.moment.write().unwrap().turn_open = true;
        tui.on_event(AgentEvent::TurnComplete {
            reason: StopReason::Stopped,
            turn: Some(1),
            provider_failure: None,
        });
        assert!(host.moment.read().unwrap().suggestion.is_none());
    }

    /// Issue #1909, in the order a stop really arrives: the runtime ends the
    /// turn, the (unordered) empty queue list may come first, and only then
    /// does it hand the `/queue` line back under its receipt. The words come
    /// back to the composer, not the last prompt sent.
    #[test]
    fn a_queued_line_comes_back_after_the_turn_it_waited_for_was_stopped() {
        use atomcode_kernel::event::{AgentEvent, CommandError, StopReason};

        let (host, tui) = super::assemble(crate::surface::Headless::new(100, 24));
        tui.client.follow("lead");
        {
            let mut m = host.moment.write().unwrap();
            m.viewing = "lead".into();
            m.turn_open = true;
            m.last_sent = Some(std::sync::Arc::new("the prompt that ran".into()));
            m.input = "a draft".into();
        }
        host.add_queued_after_turn("tui-7", "first");
        host.add_queued_after_turn("tui-8", "second");
        host.add_queued_after_turn("tui-9", "third");
        host.set_runtime_queue(Vec::new(), Vec::new());
        tui.on_event(AgentEvent::TurnComplete {
            reason: StopReason::Cancelled,
            turn: Some(1),
            provider_failure: None,
        });
        // Refused one by one, oldest first, each settled as it comes.
        for receipt in ["tui-7", "tui-8", "tui-9"] {
            tui.on_event(AgentEvent::Rejected {
                command: receipt.into(),
                error: CommandError::NotRunning,
            });
        }
        let m = host.moment.read().unwrap();
        assert_eq!(
            m.input, "first\nsecond\nthird\na draft",
            "in the order they were queued, ahead of the draft"
        );
        assert!(m.queued.is_empty());
    }

    /// What was handed back before only counts as still in the composer as
    /// whole lines: a draft that starts with the same words is left whole.
    #[test]
    fn a_hand_back_does_not_split_a_draft_that_starts_with_the_last_one() {
        let (host, tui) = super::assemble(crate::surface::Headless::new(100, 24));
        tui.hand_back(vec!["fix".into()]);
        assert_eq!(host.moment.read().unwrap().input, "fix");
        host.moment.write().unwrap().input = "fix the bug".into();
        tui.hand_back(vec!["later".into()]);
        assert_eq!(host.moment.read().unwrap().input, "later\nfix the bug");
    }

    #[test]
    fn a_live_completion_offers_the_open_todo_without_waiting_for_the_model() {
        use atomcode_kernel::event::{AgentEvent, StopReason};
        use atomcode_kernel::session::{Committed, SessionEvent};
        use atomcode_kernel::tool::ToolCall;

        let (host, tui) = super::assemble(crate::surface::Headless::new(100, 24));
        tui.client.follow("lead");
        host.moment.write().unwrap().viewing = "lead".into();
        let end = |turn| AgentEvent::TurnComplete {
            reason: StopReason::Stopped,
            turn: Some(turn),
            provider_failure: None,
        };

        for (turn, status) in [(1, "pending"), (2, "completed")] {
            let seq = (turn - 1) * 4;
            let call_id = format!("todo-{turn}");
            let facts = [
                SessionEvent::AssistantMessage {
                    turn,
                    round: 0,
                    text: String::new(),
                    reasoning: String::new(),
                    tool_calls: vec![ToolCall {
                        id: call_id.clone(),
                        name: "todowrite".into(),
                        arguments: format!(
                            r#"{{"todos":[{{"content":"add tests","status":"{status}"}}]}}"#
                        ),
                    }],
                    reasoning_blocks: Vec::new(),
                    meta: None,
                },
                SessionEvent::ToolResultLogged {
                    turn,
                    round: 0,
                    call_id,
                    content: "ok".into(),
                    is_error: false,
                    images: Vec::new(),
                },
                SessionEvent::TurnEnd {
                    turn,
                    stop: StopReason::Stopped,
                    error: None,
                },
            ];
            for (index, event) in facts.into_iter().enumerate() {
                tui.on_event(AgentEvent::Fact(Box::new(Committed {
                    session: "lead".into(),
                    seq: seq + index as u64 + 1,
                    at: 0,
                    event,
                })));
            }

            // Applying persisted facts alone must not display a suggestion.
            assert!(host.moment.read().unwrap().suggestion.is_none());
            host.moment.write().unwrap().turn_open = true;
            tui.on_event(end(turn));

            if turn == 1 {
                let expected = super::t(super::Msg::ComposerContinueTodo { title: "add tests" });
                assert_eq!(
                    host.moment.read().unwrap().suggestion.as_deref(),
                    Some(expected.as_ref())
                );
                assert!(took_suggestion(&host.moment, "lead", "Run the tests"));
                assert_eq!(
                    host.moment.read().unwrap().suggestion.as_deref(),
                    Some("Run the tests")
                );
                tui.on_event(AgentEvent::Fact(Box::new(Committed {
                    session: "lead".into(),
                    seq: seq + 4,
                    at: 0,
                    event: SessionEvent::Interrupted { turn, undone: true },
                })));
                assert!(host.moment.read().unwrap().suggestion.is_none());
            } else {
                assert!(host.moment.read().unwrap().suggestion.is_none());
            }
        }
    }

    /// 一句猜出来的话,只在它还适用的时候留着。
    ///
    /// **拒的那几种才是这条判据的内容**。尤其「有人正在打字就不接」:只是
    /// 不画的话,那句话还在手里,人删光自己写了一半的东西之后它会冒出来 ——
    /// 一个刚决定什么都不说的人,面前出现了一句替他想好的话。
    #[test]
    fn a_guess_is_kept_only_while_it_still_applies() {
        let moment = idle("lead");
        assert!(took_suggestion(&moment, "lead", "接着把登录那条补上"));
        assert_eq!(
            moment.read().unwrap().suggestion.as_deref(),
            Some("接着把登录那条补上")
        );
        // 同一句话再来一次不是新消息。
        assert!(!took_suggestion(&moment, "lead", "接着把登录那条补上"));

        // 别人的会话里采到的,不许画在这块屏幕上。
        let moment = idle("lead");
        assert!(!took_suggestion(&moment, "member-2", "换个方向试试"));
        assert!(moment.read().unwrap().suggestion.is_none());

        // 有人正在打字。
        let moment = idle("lead");
        moment.write().unwrap().input = "我自己".into();
        assert!(!took_suggestion(&moment, "lead", "换个方向试试"));
        assert!(moment.read().unwrap().suggestion.is_none());

        // 回合还在跑:这句猜的是「一个回合结束之后」,而这里还没结束。
        let moment = idle("lead");
        moment.write().unwrap().turn_started = Some(Default::default());
        assert!(!took_suggestion(&moment, "lead", "换个方向试试"));

        // 空话不是话;模型给的换行与控制字符压成一行,否则编辑区下面那一行
        // 会被撑开,而 ESC 能把自己的转义序列夹带上屏。
        let moment = idle("lead");
        assert!(!took_suggestion(&moment, "lead", "   "));
        assert!(took_suggestion(&moment, "lead", "两行\n并成\u{1b}一行"));
        assert_eq!(
            moment.read().unwrap().suggestion.as_deref(),
            Some("两行 并成 一行")
        );
    }

    /// 空行才收,而且只收那一句猜的话。
    ///
    /// **这道守卫就是这条判据的全部内容。** `accept_ghost` 在**非空**行上还会接
    /// 历史补全,而 Tab 跟这里共用一个手势——设置把 Tab 变成模式键时,Tab 还排在
    /// 模式键之前。那种情况下 Tab 悄悄去补全历史,就是一个没人告诉过的键抢了
    /// 一个告诉过的键的活。
    #[test]
    fn the_guess_is_taken_only_into_an_empty_field() {
        let moment = idle("lead");
        assert!(took_suggestion(&moment, "lead", "接着把登录那条补上"));
        let mut m = moment.write().unwrap();
        m.input = "接着".into();
        m.caret = m.input.len();
        m.history = std::sync::Arc::new(vec!["接着把登录那条补上".into()]);

        assert!(!take_suggestion(&mut m), "非空行不是这个手势的");
        assert_eq!(m.input, "接着", "而且什么都没往里接");
        assert!(m.suggestion.is_some(), "那句话留着,等行清空再说");

        // → 在同一个位置仍旧接历史补全:两种手势的差别正在这里。
        assert!(accept_ghost(&mut m));
        assert_eq!(m.input, "接着把登录那条补上");
    }

    /// 屏上没画出来的那句话,也收不进来:回合在跑时它不画,Tab/→ 就不能把它塞进
    /// 编辑区 —— 那是一行看不见就冒出来的字,Tab 当模式键时还吞掉了这一下。
    #[test]
    fn a_guess_not_drawn_is_not_taken() {
        let moment = idle("lead");
        assert!(took_suggestion(&moment, "lead", "接着把登录那条补上"));
        let mut m = moment.write().unwrap();
        m.activity = crate::moment::Activity::Working;
        assert!(!take_suggestion(&mut m), "回合在跑");
        assert!(m.input.is_empty());
        m.activity = crate::moment::Activity::Idle;
        assert!(take_suggestion(&mut m), "空闲了就照常收");
    }

    /// 编辑区空着的时候,→ 收下那句话 —— 和它收下历史 ghost 是同一个手势。
    ///
    /// 收下之后**这句猜的话就没了**:留着的话,人把它删掉之后它会再冒出来,
    /// 而那正是「删掉」要表达的意思的反面。
    #[test]
    fn right_takes_the_guess_into_an_empty_field_and_it_is_then_gone() {
        let moment = idle("lead");
        assert!(took_suggestion(&moment, "lead", "接着把登录那条补上"));
        let mut m = moment.write().unwrap();
        assert!(accept_ghost(&mut m));
        assert_eq!(m.input, "接着把登录那条补上");
        assert_eq!(m.caret, m.input.len());
        assert!(m.suggestion.is_none(), "收下之后就不该再有了");
        drop(m);

        // 没有猜的话,空编辑区上的 → 什么也不做 —— 这个键不许让人意外。
        let empty = idle("lead");
        let mut m = empty.write().unwrap();
        assert!(!accept_ghost(&mut m));
        m.suggestion = Some(" \t".into());
        assert!(!accept_ghost(&mut m));
        assert!(m.input.is_empty());
        assert_eq!(m.caret, 0);
    }
}

#[cfg(test)]
mod autonomy_tests {
    use super::{flush_held_goal_end, took_autonomy, took_goal_end};
    use crate::moment::Moment;
    use std::sync::RwLock;

    fn running(round: u32) -> atomcode_host_api::Running {
        atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            what: "测试全绿".into(),
            round,
            of: Some(40),
            elapsed_secs: 90,
            paused: None,
        }
    }

    #[test]
    fn goal_stage_transitions_are_neutral_deduplicated_and_session_scoped() {
        use atomcode_host_api::GoalStage;
        let host = crate::host::Host::new(
            std::sync::Arc::new(crate::module::Modules::new()),
            crate::host::default_layout(),
        );
        {
            let mut m = host.moment.write().unwrap();
            m.lead = "lead".into();
            m.viewing = "lead".into();
        }
        let mut progress = running(0);
        progress.goal_stage = Some(GoalStage::Working);
        super::took_goal_progress(&host, "lead", Some(progress.clone()));
        assert_eq!(host.stream.read().unwrap().len(), 0);
        progress.recovering = true;
        progress.goal_stage = Some(GoalStage::Evaluating);
        super::took_goal_progress(&host, "lead", Some(progress.clone()));
        assert_eq!(host.stream.read().unwrap().len(), 1);
        progress.elapsed_secs += 1;
        super::took_goal_progress(&host, "lead", Some(progress.clone()));
        assert_eq!(
            host.stream.read().unwrap().len(),
            1,
            "a clock update repeated the stage announcement"
        );
        super::took_goal_progress(&host, "member", Some(progress.clone()));
        assert_eq!(
            host.stream.read().unwrap().len(),
            1,
            "background work polluted the visible transcript"
        );
        progress.recovering = false;
        progress.round = 1;
        progress.goal_stage = Some(GoalStage::Continuing);
        progress.goal_detail = Some("coverage needs verification".into());
        let notice = super::goal_stage_notice(None, &progress).unwrap();
        assert!(notice.contains("coverage needs verification"));
        super::took_goal_progress(&host, "lead", Some(progress.clone()));
        assert_eq!(host.stream.read().unwrap().len(), 2);
        progress.goal_stage = Some(GoalStage::Recovering);
        progress.recovering = true;
        super::took_goal_progress(&host, "lead", Some(progress.clone()));
        assert_eq!(host.stream.read().unwrap().len(), 3);
        progress.retry_in_secs = Some(30);
        super::took_goal_progress(&host, "lead", Some(progress.clone()));
        assert_eq!(host.stream.read().unwrap().len(), 3);
        progress.recovering = false;
        progress.goal_stage = Some(GoalStage::Paused);
        progress.paused = Some("retry budget exhausted".into());
        super::took_goal_progress(&host, "lead", Some(progress));
        assert_eq!(host.stream.read().unwrap().len(), 4);
    }

    /// A status line can only move on its own if something pushes to it. The
    /// host announces each round; the screen keeps the latest.
    ///
    /// The three answers that matter are different: a new round moved
    /// something, the same round did not (a screen that redrew on every
    /// identical announcement would blink for no reason), and the end clears it
    /// rather than leaving the last round on screen forever.
    #[test]
    fn the_screen_keeps_what_the_host_pushes_about_a_running_goal() {
        let moment = RwLock::new(Moment {
            lead: "lead".into(),
            viewing: "lead".into(),
            ..Moment::default()
        });

        assert!(took_autonomy(&moment, "lead", Some(running(3))));
        assert_eq!(
            moment.read().unwrap().autonomy.as_ref().map(|r| r.round),
            Some(3)
        );
        // The same news again is not news.
        assert!(!took_autonomy(&moment, "lead", Some(running(3))));
        assert!(took_autonomy(&moment, "lead", Some(running(4))));
        // Over: the line goes away rather than freezing on round 4.
        assert!(took_autonomy(&moment, "lead", None));
        assert!(moment.read().unwrap().autonomy.is_none());
    }

    /// A goal that ended is said once in the conversation on screen, and not
    /// at all for a session nobody is looking at (a member's goal).
    #[test]
    fn a_goal_that_ended_is_said_where_it_is_watched() {
        let host = crate::host::Host::new(
            std::sync::Arc::new(crate::module::Modules::new()),
            crate::host::default_layout(),
        );
        {
            let mut m = host.moment.write().unwrap();
            m.lead = "lead".into();
            m.viewing = "lead".into();
        }
        assert!(!took_goal_end(
            &host,
            "lead~scout",
            "测试全绿".into(),
            true,
            None
        ));
        assert_eq!(host.stream.read().unwrap().len(), 0);
        assert!(took_goal_end(&host, "lead", "测试全绿".into(), true, None));
        {
            let stream = host.stream.read().unwrap();
            assert_eq!(stream.len(), 1);
            assert_eq!(stream.slots()[0].block().kind(), "goal_end");
        }

        // The lead's goal ends while a member is on screen: nothing is written
        // into the member's view; it is said when the lead is back.
        let host = crate::host::Host::new(
            std::sync::Arc::new(crate::module::Modules::new()),
            crate::host::default_layout(),
        );
        {
            let mut m = host.moment.write().unwrap();
            m.lead = "lead".into();
            m.viewing = "lead~scout".into();
        }
        took_autonomy(&host.moment, "lead", Some(running(3)));
        host.moment.write().unwrap().now = crate::moment::Timestamp::millis(10_000);
        assert!(!took_goal_end(&host, "lead", "测试全绿".into(), true, None));
        assert_eq!(
            host.moment
                .read()
                .unwrap()
                .held_goal_end
                .as_ref()
                .unwrap()
                .elapsed_ms,
            Some(100_000)
        );
        took_autonomy(&host.moment, "lead", None);
        host.moment.write().unwrap().now = crate::moment::Timestamp::millis(60_000);
        assert_eq!(
            host.stream.read().unwrap().len(),
            0,
            "not in the member's view"
        );
        assert!(!flush_held_goal_end(&host), "still the member on screen");
        host.moment.write().unwrap().viewing = "lead".into();
        assert!(flush_held_goal_end(&host), "said once the lead is back");
        assert_eq!(host.stream.read().unwrap().len(), 1);
        let stream = host.stream.read().unwrap();
        let text = stream.slots()[0]
            .block()
            .content
            .lines(&crate::block::RenderCtx::bare(160))
            .iter()
            .map(|line| line.plain())
            .collect::<String>();
        assert!(
            text.contains("耗时 1m40s"),
            "goal end is frozen before returning to its view: {text}"
        );
        drop(stream);
        assert!(!flush_held_goal_end(&host), "and only once");
    }

    #[test]
    fn goal_end_uses_the_final_runtime_usage_instead_of_a_stale_sample() {
        let host = crate::host::Host::new(
            std::sync::Arc::new(crate::module::Modules::new()),
            crate::host::default_layout(),
        );
        {
            let mut m = host.moment.write().unwrap();
            m.lead = "lead".into();
            m.viewing = "lead".into();
        }
        took_autonomy(&host.moment, "lead", Some(running(1)));
        let mut final_state = running(2);
        final_state.elapsed_secs = 120;
        final_state.usage = Some(atomcode_host_api::TokenTotals {
            input: 10_000,
            output: 500,
            cached: 7_000,
        });
        assert!(took_goal_end(
            &host,
            "lead",
            "finish".into(),
            true,
            Some(final_state)
        ));
        let stream = host.stream.read().unwrap();
        let text = stream.slots()[0]
            .block()
            .content
            .lines(&crate::block::RenderCtx::bare(200))
            .iter()
            .map(|l| l.plain())
            .collect::<String>();
        for part in ["耗时 2m0s", "↑ 10.0K", "↓ 500", "缓存 70.00%"] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    /// A member running a goal must not write on the lead's line.
    ///
    /// Sessions are announced by name for this reason: with a team, several are
    /// running at once, and what is drawn belongs to the one on screen.
    #[test]
    fn news_about_a_session_nobody_is_watching_is_dropped() {
        let moment = RwLock::new(Moment {
            lead: "lead".into(),
            viewing: "lead".into(),
            ..Moment::default()
        });
        assert!(!took_autonomy(&moment, "member-2", Some(running(9))));
        assert!(moment.read().unwrap().autonomy.is_none());

        // Switch to that member and it is that member's line.
        moment.write().unwrap().viewing = "member-2".into();
        assert!(took_autonomy(&moment, "member-2", Some(running(9))));
        assert_eq!(
            moment.read().unwrap().autonomy.as_ref().map(|r| r.round),
            Some(9)
        );
    }
}

#[cfg(test)]
mod policy_tests {
    use super::policy_options;
    use atomcode_kernel::event::{PolicyIntervention, PolicyRecoveryAction as A};

    /// A policy intervention becomes a question with the intervention's own
    /// ways out — and only those
    /// (`docs/plans/2026-09-18-tui-panels-and-commands-inventory.md` A7).
    ///
    /// The words are the ones the `policy` command takes, so what a person
    /// picks is what runs. Offering a way out the kernel did not name would be
    /// offering something that gets refused after they choose it.
    #[test]
    fn a_policy_intervention_offers_its_own_ways_out_and_no_others() {
        let intervention = PolicyIntervention::credential_shell_blocked();
        let offered = policy_options(&intervention);
        assert_eq!(
            offered.len(),
            intervention.actions.len(),
            "one row per way out this intervention actually has: {:?}",
            intervention.actions
        );
        // Every row is named in words a person reads, and valued in the word
        // the command takes.
        for answer in &offered {
            assert!(
                ["done", "skip", "how", "end"].contains(&answer.value.as_str()),
                "unexpected value: {answer:?}"
            );
            assert!(!answer.label.is_empty(), "a row with no words: {answer:?}");
        }

        // An intervention with nothing on offer is not a question at all.
        let empty = PolicyIntervention {
            actions: Vec::new(),
            ..PolicyIntervention::credential_shell_blocked()
        };
        assert!(policy_options(&empty).is_empty());

        // And the order is the intervention's, not this screen's.
        let reordered = PolicyIntervention {
            actions: vec![A::EndTask, A::SkipStep],
            ..PolicyIntervention::credential_shell_blocked()
        };
        assert_eq!(
            policy_options(&reordered)
                .iter()
                .map(|a| a.value.clone())
                .collect::<Vec<_>>(),
            vec!["end".to_string(), "skip".to_string()]
        );
    }
}

#[cfg(all(test, unix))]
mod askpass_tests {
    use super::*;
    use crate::module::Mounted;
    use crate::modules::{input, status, transcript};
    use crate::surface::{Key, KeyPress, Mods};
    use atomcode_capabilities::askpass::server::AskpassPrompt;

    fn screen() -> Arc<crate::host::Host> {
        let mods = Arc::new(crate::module::Modules::new());
        mods.add_producer(transcript::Transcript::new()).unwrap();
        mods.add_view(Arc::new(Mounted::<status::Status>::new()))
            .unwrap();
        mods.add_view(Arc::new(Mounted::<input::Input>::new()))
            .unwrap();
        Arc::new(crate::host::Host::new(mods, crate::host::default_layout()))
    }

    fn press(key: Key) -> KeyPress {
        KeyPress {
            key,
            mods: Mods::NONE,
        }
    }

    fn typed(host: &crate::host::Host, text: &str) {
        for c in text.chars() {
            assert!(
                !host.secret_key(press(Key::Char(c))),
                "typing does not close the prompt"
            );
        }
    }

    /// What the composer is showing right now, drawn.
    fn field(host: &crate::host::Host) -> String {
        host.compose((60, 12))
            .part(input::ID)
            .expect("the field is on screen")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A password `sudo` asks for reaches the screen **on the composer's line**,
    /// and what the person types reaches the one waiting for it — which is what
    /// makes a `sudo` inside a tool call finish instead of hanging on a tty this
    /// screen owns (`docs/plans/2026-09-18-tui-panels-and-commands-inventory.md`
    /// P0-1).
    #[tokio::test]
    async fn a_password_sudo_asks_for_is_answered_from_the_screen() {
        let host = screen();
        let (wake, mut woken) = mpsc::unbounded_channel();
        let (asking, prompts) = tokio::sync::mpsc::channel(4);
        let pump = tokio::spawn(answer_prompts(host.clone(), wake, prompts));

        let (reply, answered) = tokio::sync::oneshot::channel();
        asking
            .send(AskpassPrompt {
                prompt: "[sudo] password for lichao:".into(),
                key: "sudo".into(),
                reply,
            })
            .await
            .unwrap();
        // The loop is woken: the prompt arrives mid-turn, when nothing else is
        // waking it, and a modal nobody repaints is a modal nobody sees.
        // With a deadline: a screen that is never told to repaint would
        // otherwise make this judgement hang, and a hang reports as slow rather
        // than as wrong.
        let woke = tokio::time::timeout(std::time::Duration::from_secs(5), woken.recv()).await;
        assert!(
            matches!(woke, Ok(Some(Wake::Fact))),
            "the screen is told to repaint (timed out or wrong wake)"
        );
        assert!(host.secret_waiting(), "the prompt is up");
        let asked = field(&host);
        assert!(
            asked.contains("password for lichao"),
            "asked in the words the program used, on the line: {asked:?}"
        );

        typed(&host, "hunter2");
        // One mask glyph per character and not one of the characters: the field
        // is the composer's, and what is typed into it here is not.
        let masked = field(&host);
        assert_eq!(
            masked.matches("•").count(),
            7,
            "a keystroke shows, as a mask: {masked:?}"
        );
        assert!(!masked.contains("hunter2"), "{masked:?}");
        assert!(
            host.secret_key(press(Key::Enter)),
            "enter closes the prompt"
        );
        assert_eq!(answered.await.unwrap().as_deref(), Some("hunter2"));
        assert!(
            !host.secret_waiting(),
            "and the field is the composer's again"
        );
        drop(asking);
        pump.await.unwrap();
    }

    /// Esc reaches the asking program as a refusal, never as an empty password:
    /// `sudo` given an empty one *tries* it and burns an attempt.
    #[tokio::test]
    async fn esc_reaches_sudo_as_a_refusal_not_as_an_empty_password() {
        let host = screen();
        let (wake, _woken) = mpsc::unbounded_channel();
        let (asking, prompts) = tokio::sync::mpsc::channel(4);
        let pump = tokio::spawn(answer_prompts(host.clone(), wake, prompts));

        let (reply, answered) = tokio::sync::oneshot::channel();
        asking
            .send(AskpassPrompt {
                prompt: "password:".into(),
                key: "sudo".into(),
                reply,
            })
            .await
            .unwrap();
        while !host.secret_waiting() {
            tokio::task::yield_now().await;
        }
        typed(&host, "half a password");
        assert!(host.secret_key(press(Key::Esc)), "esc closes the prompt");
        assert_eq!(answered.await.unwrap(), None, "a refusal, not a blank");
        drop(asking);
        pump.await.unwrap();
    }

    /// The other half: a child process can find the server. Without the env
    /// vars and a script to exec, `sudo` never asks at all — it goes to the tty
    /// and hangs, which is the state this replaced.
    #[tokio::test]
    async fn a_child_process_can_find_the_prompt_we_would_answer() {
        let host = screen();
        let (wake, _woken) = mpsc::unbounded_channel();
        let guard = serve_askpass(host, wake, ".ours").expect("the server starts");
        let env = atomcode_capabilities::askpass::current_env()
            .expect("the environment a child is given");
        assert!(env.sock_path.exists(), "the socket is there to connect to");
        assert!(
            env.askpass_script.is_file(),
            "and a script for sudo to exec: {:?}",
            env.askpass_script
        );
        assert!(!env.token.is_empty(), "with a token to authenticate");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&env.askpass_script)
            .unwrap()
            .permissions()
            .mode();
        assert!(mode & 0o111 != 0, "executable: {mode:o}");
        drop(guard);
    }
}

#[cfg(test)]
mod at_menu_tests {
    use super::*;

    /// Wait for the background walk to land, bounded.
    ///
    /// The index answers from a shallow depth-1 warm-up on the first call and
    /// replaces it when the full walk finishes, so a judgement about anything
    /// deeper has to let that finish. Bounded so a broken walk fails the test
    /// rather than hanging it.
    fn eventually(
        index: &Mutex<Option<(std::path::PathBuf, FileIndex)>>,
        cwd: &str,
        prefix: &str,
        want: impl Fn(&[crate::menu::Item]) -> bool,
    ) -> Vec<crate::menu::Item> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let got = paths_under(index, cwd, prefix, ".ours");
            if want(&got) {
                return got;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the walk never produced it: {got:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn labels(items: &[crate::menu::Item]) -> Vec<String> {
        items.iter().map(|i| i.label.clone()).collect()
    }

    /// Taking a row of the `@` menu puts the path on the line; it is not a
    /// command. Sent as `/{row}` it came back as 「没有 /@.cargo/ 这条命令」.
    #[test]
    fn taking_an_at_row_puts_the_path_on_the_line() {
        use atomcode_capabilities::file_index::detect_at_mention;
        let mut m = crate::moment::Moment::default();
        let typing = |m: &mut crate::moment::Moment, text: &str| {
            m.input = text.into();
            m.caret = m.input.len();
        };

        // A folder: its separator stays last and the caret stays in the
        // token, so the menu walks into it.
        typing(&mut m, "看看 @.car");
        assert!(put_path(&mut m, "@.cargo/"));
        assert_eq!(m.input, "看看 @.cargo/");
        assert_eq!(m.caret, m.input.len());
        assert_eq!(
            detect_at_mention(&m.input, m.caret).as_deref(),
            Some(".cargo/")
        );

        // A file under it: finished with a space, and the caret past it is no
        // longer in a mention — the menu has nothing left to offer, and what
        // is typed next is the message, not more path.
        assert!(put_path(&mut m, "@.cargo/config.toml"));
        assert_eq!(m.input, "看看 @.cargo/config.toml ");
        assert_eq!(m.caret, m.input.len());
        assert_eq!(detect_at_mention(&m.input, m.caret), None);

        // In the middle of the line: the whole token under the caret is
        // replaced, and what follows it is kept.
        m.input = "改 @sr 里的 bug".into();
        m.caret = "改 @s".len();
        assert!(put_path(&mut m, "@src/main.rs"));
        assert_eq!(m.input, "改 @src/main.rs  里的 bug");
        assert_eq!(m.caret, "改 @src/main.rs ".len());

        // Not in a mention: nothing is touched.
        typing(&mut m, "写信给 li@example.com");
        assert!(!put_path(&mut m, "@x"));
        assert_eq!(m.input, "写信给 li@example.com");
    }

    /// `@` finds a file by name wherever it is, and never offers an ignored one.
    ///
    /// Both halves are the point of using the product's own index instead of
    /// listing a directory: a single-level `read_dir` can only complete what is
    /// in the folder already typed, and it has no idea what `.gitignore` says —
    /// so it offers build output and cannot find a file three directories down
    /// that the person knows the name of.
    #[test]
    fn the_at_menu_finds_a_file_by_name_at_any_depth_and_skips_ignored_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/http/handler")).expect("dirs");
        std::fs::create_dir_all(root.join("target/debug")).expect("dirs");
        std::fs::write(root.join(".gitignore"), "target/\n").expect("write");
        std::fs::write(root.join("src/http/handler/ApplyStockController.java"), "x")
            .expect("write");
        std::fs::write(root.join("target/debug/build-junk.java"), "x").expect("write");
        std::fs::write(root.join("README.md"), "x").expect("write");

        let index = Mutex::new(None);
        let cwd = root.to_string_lossy().into_owned();

        // Across levels, and case-insensitively: what was typed appears
        // nowhere in the directory the person is standing in.
        let found = eventually(&index, &cwd, "applystock", |items| !items.is_empty());
        assert_eq!(
            labels(&found),
            vec!["src/http/handler/ApplyStockController.java".to_string()],
            "a file several directories down is found by its name alone"
        );

        // And the ignored tree is not offered — not the file, not the folder.
        let all = paths_under(&index, &cwd, "", ".ours");
        let shown = labels(&all).join(" ");
        assert!(
            !shown.contains("target"),
            "an ignored directory is not a completion: {shown}"
        );
        assert!(shown.contains("README.md"), "{shown}");
        let junk = paths_under(&index, &cwd, "junk", ".ours");
        assert!(labels(&junk).is_empty(), "{junk:?}");
    }

    /// Changing directory re-points the index rather than answering from the
    /// tree that was left behind.
    #[test]
    fn a_change_of_directory_moves_the_index_with_it() {
        let first = tempfile::tempdir().expect("tempdir");
        let second = tempfile::tempdir().expect("tempdir");
        std::fs::write(first.path().join("only-here.rs"), "x").expect("write");
        std::fs::write(second.path().join("over-there.rs"), "x").expect("write");

        let index = Mutex::new(None);
        let here = first.path().to_string_lossy().into_owned();
        let there = second.path().to_string_lossy().into_owned();

        let found = eventually(&index, &here, "only", |items| !items.is_empty());
        assert_eq!(labels(&found), vec!["only-here.rs".to_string()]);

        let moved = eventually(&index, &there, "over", |items| !items.is_empty());
        assert_eq!(labels(&moved), vec!["over-there.rs".to_string()]);
        assert!(
            labels(&paths_under(&index, &there, "only", ".ours")).is_empty(),
            "the directory that was left behind is no longer offered"
        );
    }
}

#[cfg(test)]
mod resume_preview_tests {
    use super::*;
    use crate::module::Mounted;
    use crate::surface::{Key, KeyPress};
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};

    #[derive(Default)]
    struct Store(Mutex<Vec<String>>);

    #[async_trait]
    impl crate::resume::Resume for Store {
        async fn delete(&self, _: &str) -> Result<(), String> {
            unreachable!()
        }

        async fn preview(&self, session: &str) -> Result<Vec<String>, String> {
            self.0.lock().unwrap().push(session.to_owned());
            Ok(vec![session.to_owned()])
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn resume_previews_read_only_the_row_where_the_cursor_settles() {
        let (host, tui) = assemble(Headless::new(80, 24));
        host.modules
            .add_view(Arc::new(Mounted::<crate::modules::resume::Resume>::new()))
            .unwrap();
        let store = Arc::new(Store::default());
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        let _ = app.context().provide::<ResumeSvc>(store.clone());
        *tui.ctx.lock().unwrap() = Some(app.context());
        let view = crate::resume::ResumeView::new(
            ["first", "second", "third"]
                .into_iter()
                .map(|id| crate::resume::Session {
                    id: id.to_owned(),
                    title: None,
                    working_dir: None,
                    updated_at: 0,
                    turns: 2,
                    needs_newer_version: false,
                    scheduled: false,
                    held: None,
                })
                .collect(),
        );

        tui.act(Action::OpenResume(view.clone()), &tui.client);
        tui.run_resume_key(KeyPress::plain(Key::Down));
        tokio::time::advance(RESUME_PREVIEW_DELAY / 2).await;
        tui.run_resume_key(KeyPress::plain(Key::Down));
        tokio::time::advance(RESUME_PREVIEW_DELAY / 2).await;
        tokio::task::yield_now().await;
        assert!(store.0.lock().unwrap().is_empty());

        tokio::time::advance(RESUME_PREVIEW_DELAY).await;
        tokio::task::yield_now().await;
        assert_eq!(*store.0.lock().unwrap(), ["third"]);
        let third = host
            .moment
            .read()
            .unwrap()
            .resume_preview
            .as_ref()
            .unwrap()
            .request;

        tui.run_resume_key(KeyPress::plain(Key::Up));
        tui.run_resume_key(KeyPress::plain(Key::Esc));
        tui.act(Action::OpenResume(view), &tui.client);
        tui.run_resume_key(KeyPress::plain(Key::Down));
        tui.run_resume_key(KeyPress::plain(Key::Down));
        assert!(!host.show_resume_preview("third", third, vec!["stale".into()]));
        tokio::time::advance(RESUME_PREVIEW_DELAY * 2).await;
        tokio::task::yield_now().await;
        assert_eq!(*store.0.lock().unwrap(), ["third", "third"]);
        assert_eq!(
            host.moment
                .read()
                .unwrap()
                .resume_preview
                .as_ref()
                .unwrap()
                .lines
                .as_deref(),
            Some(&["third".to_owned()][..]),
        );
    }
}

#[cfg(test)]
mod mcp_panel_tests {
    use super::*;
    use crate::module::Mounted;
    use crate::surface::{Key, KeyPress};
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};

    /// A port with one server, a page for it, and an action that lands.
    struct FakeMcp;

    fn server(state: crate::mcp::McpState) -> crate::mcp::McpRow {
        crate::mcp::McpRow {
            name: "figma".to_string(),
            state,
            source: "project".to_string(),
            tool_count: 3,
            config_path: None,
        }
    }

    #[async_trait]
    impl crate::mcp::Mcp for FakeMcp {
        async fn list(&self) -> Result<crate::mcp::McpView, String> {
            Ok(crate::mcp::McpView::new(vec![server(
                crate::mcp::McpState::NeedsAuthentication,
            )]))
        }

        async fn detail(&self, server: &str) -> Result<crate::mcp::McpDetail, String> {
            Ok(crate::mcp::McpDetail {
                name: server.to_string(),
                state: crate::mcp::McpState::NeedsAuthentication,
                source: "project".to_string(),
                transport: crate::mcp::Transport::Http {
                    url: "https://mcp.figma.com/mcp".to_string(),
                },
                auth: crate::mcp::Auth::OAuth {
                    authenticated: false,
                },
                tool_count: 3,
                config_path: Some("/tmp/example/.mcp.json".to_string()),
            })
        }

        /// The action lands: the server comes back connected, which is the one
        /// difference the screen can see for itself.
        async fn act(
            &self,
            _server: &str,
            _action: crate::mcp::Action,
        ) -> Result<crate::mcp::McpView, String> {
            Ok(crate::mcp::McpView::new(vec![server(
                crate::mcp::McpState::Connected,
            )]))
        }
    }

    /// 两台服务器,而且**记下**每一次动作是冲着谁发的——判据要看的正是这个:
    /// 「动作发对了」不能只看屏幕上画的是谁,要看真发出去的那一份。
    struct TwoServers {
        asked: Arc<std::sync::Mutex<Vec<(String, crate::mcp::Action)>>>,
    }

    fn named(name: &str, state: crate::mcp::McpState) -> crate::mcp::McpRow {
        crate::mcp::McpRow {
            name: name.to_string(),
            state,
            source: "project".to_string(),
            tool_count: 1,
            config_path: None,
        }
    }

    fn page_of(name: &str) -> crate::mcp::McpDetail {
        crate::mcp::McpDetail {
            name: name.to_string(),
            state: crate::mcp::McpState::NeedsAuthentication,
            source: "project".to_string(),
            transport: crate::mcp::Transport::Http {
                url: "https://example.invalid/mcp".to_string(),
            },
            auth: crate::mcp::Auth::OAuth {
                authenticated: false,
            },
            tool_count: 1,
            config_path: None,
        }
    }

    #[async_trait]
    impl crate::mcp::Mcp for TwoServers {
        async fn list(&self) -> Result<crate::mcp::McpView, String> {
            Ok(crate::mcp::McpView::new(vec![
                named("alpha", crate::mcp::McpState::NeedsAuthentication),
                named("beta", crate::mcp::McpState::NeedsAuthentication),
            ]))
        }

        async fn detail(&self, server: &str) -> Result<crate::mcp::McpDetail, String> {
            Ok(page_of(server))
        }

        async fn act(
            &self,
            server: &str,
            action: crate::mcp::Action,
        ) -> Result<crate::mcp::McpView, String> {
            self.asked
                .lock()
                .expect("asked poisoned")
                .push((server.to_string(), action));
            Ok(crate::mcp::McpView::new(vec![named(
                server,
                crate::mcp::McpState::Connected,
            )]))
        }
    }

    /// 一个上下文,端口就是给的那一个。
    fn with_port_of(tui: &Tui, port: Arc<dyn crate::mcp::Mcp>) {
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        let _ = app.context().provide::<McpSvc>(port);
        *tui.ctx.lock().expect("ctx poisoned") = Some(app.context());
    }

    /// 面板此刻在看**哪一台**。
    fn looked_at(host: &Arc<Host>) -> Option<String> {
        let m = host.moment.read().expect("moment poisoned");
        m.mcp_panel.as_ref().and_then(|p| p.detail_for.clone())
    }

    /// A screen with the MCP panel's module mounted and a wake channel on it:
    /// what a bare `/mcp` needs, plus the door the answer comes back through.
    fn screen() -> (Arc<Host>, Tui, mpsc::UnboundedReceiver<Wake>) {
        let (host, tui) = assemble(Headless::new(80, 24));
        host.modules
            .add_view(Arc::new(Mounted::<crate::modules::mcp::Mcp>::new()))
            .unwrap();
        let (wake, woken) = mpsc::unbounded_channel();
        *tui.wake.lock().expect("wake poisoned") = Some(wake);
        (host, tui, woken)
    }

    /// Fill the seam the launcher's row fills, the way the loop hands it over.
    fn with_port(tui: &Tui) {
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        let _ = app.context().provide::<McpSvc>(Arc::new(FakeMcp));
        *tui.ctx.lock().expect("ctx poisoned") = Some(app.context());
    }

    /// A context with nothing in it: the screen is up, the seam was never filled.
    fn without_port(tui: &Tui) {
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().expect("ctx poisoned") = Some(app.context());
    }

    /// A round trip is on its own task, so the test waits for the same thing the
    /// loop does: the wake it sends when it is done.
    async fn landed(woken: &mut mpsc::UnboundedReceiver<Wake>) {
        let woke = tokio::time::timeout(std::time::Duration::from_secs(5), woken.recv()).await;
        assert!(
            matches!(woke, Ok(Some(Wake::Fact))),
            "the round trip came back and said so"
        );
    }

    fn note(host: &Arc<Host>) -> Option<String> {
        let m = host.moment.read().expect("moment poisoned");
        m.mcp_panel.as_ref().and_then(|panel| panel.note.clone())
    }

    struct FailedReconnect;
    #[async_trait]
    impl crate::mcp::Mcp for FailedReconnect {
        async fn list(&self) -> Result<crate::mcp::McpView, String> {
            Ok(crate::mcp::McpView::new(vec![named(
                "figma",
                crate::mcp::McpState::Failed("dial failed".into()),
            )]))
        }
        async fn detail(&self, name: &str) -> Result<crate::mcp::McpDetail, String> {
            let mut page = page_of(name);
            page.state = crate::mcp::McpState::Failed("dial failed".into());
            page.tool_count = 0;
            Ok(page)
        }
        async fn act(
            &self,
            _: &str,
            action: crate::mcp::Action,
        ) -> Result<crate::mcp::McpView, String> {
            assert_eq!(action, crate::mcp::Action::Reconnect);
            Err("dial failed".into())
        }
    }

    #[tokio::test]
    async fn a_failed_reconnect_refreshes_the_detail_and_preserves_the_error() {
        let (host, tui, mut woken) = screen();
        with_port_of(&tui, Arc::new(FailedReconnect));
        tui.act(Action::ToggleMcp, &tui.client);
        landed(&mut woken).await;
        tui.run_mcp_key(KeyPress::plain(Key::Enter));
        landed(&mut woken).await;
        // Model the previously connected page; Reconnect is its first action.
        let mut page = page_of("figma");
        page.state = crate::mcp::McpState::Connected;
        host.mcp_detail(page);
        tui.run_mcp_key(KeyPress::plain(Key::Enter));
        landed(&mut woken).await;
        let moment = host.moment.read().unwrap();
        let detail = moment.mcp.detail_for(Some("figma")).unwrap();
        assert!(matches!(detail.state, crate::mcp::McpState::Failed(_)));
        assert_eq!(detail.tool_count, 0);
        assert_eq!(
            moment.mcp_panel.as_ref().unwrap().note.as_deref(),
            Some("dial failed")
        );
    }

    /// A port whose sign-in waits until it is cancelled, and counts the cancels.
    struct SlowSignIn {
        cancels: Arc<std::sync::atomic::AtomicUsize>,
        stopped: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl crate::mcp::Mcp for SlowSignIn {
        async fn list(&self) -> Result<crate::mcp::McpView, String> {
            FakeMcp.list().await
        }

        async fn detail(&self, server: &str) -> Result<crate::mcp::McpDetail, String> {
            FakeMcp.detail(server).await
        }

        /// Waits the way a browser sign-in does, until it is told to stop.
        async fn act(
            &self,
            _server: &str,
            _action: crate::mcp::Action,
        ) -> Result<crate::mcp::McpView, String> {
            self.stopped.notified().await;
            Err("认证已取消".to_string())
        }

        fn cancel(&self) {
            self.cancels
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.stopped.notify_one();
        }
    }

    /// `Esc` during a sign-in stops the sign-in, and the panel stays to say so.
    ///
    /// Found at a real terminal: the legend said `Esc 取消`, and `Esc` only put
    /// the panel away — the sign-in went on waiting on the browser, and its end
    /// was said to nobody. The first `Esc` has to reach the port's `cancel`, and
    /// the panel has to still be there when the sign-in answers.
    #[tokio::test]
    async fn escape_during_a_sign_in_cancels_it_and_the_panel_says_so() {
        let (host, tui, mut woken) = screen();
        let cancels = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        with_port_of(
            &tui,
            Arc::new(SlowSignIn {
                cancels: Arc::clone(&cancels),
                stopped: Arc::new(tokio::sync::Notify::new()),
            }),
        );
        tui.act(Action::ToggleMcp, &tui.client);
        landed(&mut woken).await;
        tui.run_mcp_key(KeyPress::plain(Key::Enter));
        landed(&mut woken).await;
        // 1. 认证 — the one action on a server waiting for authentication.
        tui.run_mcp_key(KeyPress::plain(Key::Enter));

        tui.run_mcp_key(KeyPress::plain(Key::Esc));
        assert_eq!(
            cancels.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the first Esc reached the sign-in"
        );
        assert!(host.mcp_open(), "and the panel stayed to hear how it ended");
        landed(&mut woken).await;

        assert!(host.mcp_open(), "still up when the sign-in answered");
        assert_eq!(note(&host).as_deref(), Some("认证已取消"), "and it says so");
        let m = host.moment.read().expect("moment poisoned");
        assert!(
            m.mcp_panel
                .as_ref()
                .is_some_and(|panel| panel.busy.is_none()),
            "nothing is running any more"
        );
    }

    struct HangingMcp;
    #[async_trait]
    impl crate::mcp::Mcp for HangingMcp {
        async fn list(&self) -> Result<crate::mcp::McpView, String> {
            std::future::pending().await
        }
        async fn detail(&self, _: &str) -> Result<crate::mcp::McpDetail, String> {
            unreachable!()
        }
        async fn act(&self, _: &str, _: crate::mcp::Action) -> Result<crate::mcp::McpView, String> {
            unreachable!()
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn mcp_read_timeout_releases_the_pending_read_for_a_retry() {
        let (host, tui, mut woken) = screen();
        with_port_of(&tui, Arc::new(HangingMcp));
        tui.act(Action::ToggleMcp, &tui.client);
        tokio::task::yield_now().await;
        assert!(
            host.moment
                .read()
                .unwrap()
                .mcp_panel
                .as_ref()
                .unwrap()
                .pending
        );
        tokio::time::advance(std::time::Duration::from_secs(5)).await;
        landed(&mut woken).await;
        assert!(
            !host
                .moment
                .read()
                .unwrap()
                .mcp_panel
                .as_ref()
                .unwrap()
                .pending
        );
        assert!(note(&host).is_some());
        with_port(&tui);
        tui.refresh_mcp();
        landed(&mut woken).await;
        assert_eq!(host.moment.read().unwrap().mcp.rows().len(), 1);
    }

    struct SettlingMcp(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl crate::mcp::Mcp for SettlingMcp {
        async fn list(&self) -> Result<crate::mcp::McpView, String> {
            let call = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(crate::mcp::McpView::new(vec![server(if call == 0 {
                crate::mcp::McpState::Connecting
            } else {
                crate::mcp::McpState::Connected
            })]))
        }
        async fn detail(&self, name: &str) -> Result<crate::mcp::McpDetail, String> {
            Ok(page_of(name))
        }
        async fn act(&self, _: &str, _: crate::mcp::Action) -> Result<crate::mcp::McpView, String> {
            unreachable!()
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_open_mcp_panel_refreshes_unsettled_rows_and_stops_when_settled() {
        let (host, tui, mut woken) = screen();
        let port = Arc::new(SettlingMcp(std::sync::atomic::AtomicUsize::new(0)));
        with_port_of(&tui, port.clone());
        tui.act(Action::ToggleMcp, &tui.client);
        landed(&mut woken).await;
        assert!(host.mcp_needs_poll());
        host.moment.write().unwrap().now = crate::moment::Timestamp::millis(999);
        tui.refresh_mcp_request(false);
        assert_eq!(port.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        host.moment.write().unwrap().now = crate::moment::Timestamp::millis(1_000);
        tui.refresh_mcp_request(false);
        landed(&mut woken).await;
        assert_eq!(
            host.moment.read().unwrap().mcp.rows()[0].state,
            crate::mcp::McpState::Connected
        );
        assert!(!host.mcp_needs_poll());
        host.moment.write().unwrap().now = crate::moment::Timestamp::millis(2_000);
        tui.refresh_mcp_request(false);
        assert_eq!(port.0.load(std::sync::atomic::Ordering::SeqCst), 2);
        host.toggle_mcp();
        tui.refresh_mcp_request(false);
        assert_eq!(port.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// The command half is in `commands.rs` — it can only ask. This is the half
    /// that says the panel really rose, and on the directory the port answered.
    #[tokio::test]
    async fn the_mcp_panel_opens_on_the_directory_the_port_answered() {
        let (host, tui, mut woken) = screen();
        with_port(&tui);

        assert!(
            !tui.act(Action::ToggleMcp, &tui.client),
            "opening a panel is not quitting"
        );
        assert!(host.mcp_open(), "the panel is up, not a printed list");
        landed(&mut woken).await;

        let m = host.moment.read().expect("moment poisoned");
        let rows = m.mcp.rows();
        assert_eq!(rows.len(), 1, "what the port answered: {rows:?}");
        assert_eq!(rows[0].name, "figma");
        assert_eq!(rows[0].state, crate::mcp::McpState::NeedsAuthentication);
    }

    /// `Enter` on a server asks the port for its page, and the page is hung on
    /// the freshly read rows, keeping list and detail on the same refresh.
    #[tokio::test]
    async fn drilling_into_a_server_puts_its_detail_on_the_panel() {
        let (host, tui, mut woken) = screen();
        with_port(&tui);
        tui.act(Action::ToggleMcp, &tui.client);
        landed(&mut woken).await;

        assert!(
            tui.run_mcp_key(KeyPress::plain(Key::Enter)),
            "a key that asked for a page owes a frame"
        );
        landed(&mut woken).await;

        let m = host.moment.read().expect("moment poisoned");
        assert_eq!(
            m.mcp_panel.as_ref().map(|panel| panel.level),
            Some(crate::mcp::Level::Detail)
        );
        assert_eq!(
            m.mcp.detail().map(|detail| detail.name.as_str()),
            Some("figma")
        );
        assert_eq!(
            m.mcp.detail().map(|detail| detail.tool_count),
            Some(3),
            "and it is the page the port sent, not a stub built here"
        );
    }

    /// 从 A 的详情退回来、立刻进 B,再按下的动作必须是发给 **B** 的。
    ///
    /// 这条盯的是最贵的那种错:B 的回包还没到时,视图里压着的是 A 的那一份详情,
    /// 而屏幕上的动作表正是照它算出来的——照单执行就是拿 A 去停用/登出/取消信任。
    /// 判据不能只看屏幕上画着谁,要看真发出去的那一份,所以端口在这里记名。
    ///
    /// `current_thread` 是判据的一部分:只有单线程运行时,两次按键之间那个「回包
    /// 还没到」的窗口才是确定的,每一步都走同一条路。少了它,这条会时红时绿。
    #[tokio::test(flavor = "current_thread")]
    async fn an_action_from_the_page_never_reaches_the_server_it_was_not_asked_for() {
        let (host, tui, mut woken) = screen();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        with_port_of(
            &tui,
            Arc::new(TwoServers {
                asked: asked.clone(),
            }),
        );

        tui.act(Action::ToggleMcp, &tui.client);
        landed(&mut woken).await;

        // 钻进 alpha,回包到了。
        tui.run_mcp_key(KeyPress::plain(Key::Enter));
        landed(&mut woken).await;
        assert_eq!(looked_at(&host), Some("alpha".to_string()), "看的是 alpha");

        // 退回列表,走到 beta 上,再钻进去——**beta 的回包还没到**,视图里仍是
        // alpha 的那一页。
        tui.run_mcp_key(KeyPress::plain(Key::Esc));
        tui.run_mcp_key(KeyPress::plain(Key::Down));
        tui.run_mcp_key(KeyPress::plain(Key::Enter));
        assert_eq!(looked_at(&host), Some("beta".to_string()), "看的是 beta");

        // 就在这一页上按 Enter:动作一次都不许落到 alpha 身上。
        tui.run_mcp_key(KeyPress::plain(Key::Enter));

        // beta 的回包到了,这时才谈得上执行。
        landed(&mut woken).await;
        tui.run_mcp_key(KeyPress::plain(Key::Enter));
        landed(&mut woken).await;

        let asked = asked.lock().expect("asked poisoned").clone();
        assert!(
            !asked.iter().any(|(server, _)| server == "alpha"),
            "一次都不许打到 alpha 身上: {asked:?}"
        );
        assert_eq!(
            asked
                .iter()
                .map(|(server, _)| server.as_str())
                .collect::<Vec<_>>(),
            vec!["beta"],
            "而发出去的那一次是 beta 的"
        );
    }

    /// One action: it goes out over the seam, and what comes back is the
    /// directory **after** it — not this screen's guess at what it did.
    #[tokio::test]
    async fn an_action_goes_over_the_seam_and_the_refreshed_list_comes_back() {
        let (host, tui, mut woken) = screen();
        with_port(&tui);
        tui.act(Action::ToggleMcp, &tui.client);
        landed(&mut woken).await;
        // 先钻进去:动作在详情层,而光标落在第一个动作上(待认证 → 认证)。
        tui.run_mcp_key(KeyPress::plain(Key::Enter));
        landed(&mut woken).await;

        assert!(
            tui.run_mcp_key(KeyPress::plain(Key::Enter)),
            "a key that asked for an action owes a frame"
        );
        landed(&mut woken).await;

        let m = host.moment.read().expect("moment poisoned");
        assert!(
            m.mcp_panel
                .as_ref()
                .is_some_and(|panel| panel.busy.is_none()),
            "the round trip is over and the panel is not waiting any more"
        );
        assert_eq!(
            m.mcp.rows()[0].state,
            crate::mcp::McpState::Connected,
            "the list is what the port said afterwards"
        );
    }

    /// A build with the panel and no port behind it says so **on the panel**: an
    /// empty table would read as "no servers are configured", which is a
    /// statement about the person's own file (设计 §6).
    #[tokio::test]
    async fn a_screen_without_the_port_says_why_the_table_is_empty() {
        let (host, tui, _woken) = screen();
        without_port(&tui);

        tui.act(Action::ToggleMcp, &tui.client);

        assert!(host.mcp_open());
        assert_eq!(
            note(&host),
            Some(t(Msg::NoMcpPort).into_owned()),
            "the panel says what is missing"
        );
    }
}

#[cfg(test)]
mod paste_burst_tests {
    use super::*;
    use crate::surface::{Input, Key, KeyPress};
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use futures::StreamExt as _;

    fn press(c: char) -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
    }
    fn enter() -> Event {
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    }

    /// Feed `script` — each event with the gap that precedes it — through the
    /// real pump, and collect what the screen was told.
    ///
    /// **Real time, deliberately.** The gap between two characters IS the
    /// judgement here: "60ms apart is a person typing" is a claim that has to
    /// be tested by really waiting 60ms. On a virtual clock the pump's timeout
    /// and the script's gap are two timers with no relationship to each other,
    /// and the assertion would pass or fail on which one tokio picked — green
    /// while saying nothing (`AGENTS.md`, 测试与构建命令: the lower-bound kind
    /// of assertion is the one not to convert). The whole file below costs
    /// under a fifth of a second.
    async fn pumped(script: Vec<(u64, Event)>) -> Vec<Input> {
        pumped_with(script, false).await
    }

    /// [`pumped`], with the pointer handed back to the terminal (`true`) or ours.
    async fn pumped_with(script: Vec<(u64, Event)>, handed_back: bool) -> Vec<Input> {
        pumped_with_scroll(script, handed_back, false).await
    }

    async fn pumped_with_scroll(
        script: Vec<(u64, Event)>,
        handed_back: bool,
        alternate_scroll: bool,
    ) -> Vec<Input> {
        let events = futures::stream::unfold(script.into_iter(), |mut rest| async move {
            let (gap_ms, event) = rest.next()?;
            tokio::time::sleep(std::time::Duration::from_millis(gap_ms)).await;
            Some((event, rest))
        })
        .fuse();
        futures::pin_mut!(events);
        let (tx, mut rx) = mpsc::unbounded_channel();
        super::pump_input(events, tx, move || handed_back, alternate_scroll, || None).await;
        let mut seen = Vec::new();
        while let Ok(Wake::Input(input)) = rx.try_recv() {
            seen.push(input);
        }
        seen
    }

    #[tokio::test]
    async fn fragmented_paste_does_not_leak_submit() {
        let seen = pumped(vec![
            (0, press('a')),
            (0, press('b')),
            (20, enter()),
            (20, press('c')),
            (0, press('d')),
            (20, enter()),
        ])
        .await;
        let submits = seen
            .iter()
            .filter(|input| {
                matches!(
                    input,
                    Input::Key(KeyPress {
                        key: Key::Enter,
                        ..
                    })
                )
            })
            .count();
        assert_eq!(submits, 0, "pasted newline leaked as an Enter key");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn paste_cap_does_not_leak_the_final_newline() {
        let mut script = vec![(0, press('x')); crate::surface::BURST_CAP];
        script.push((0, enter()));
        let seen = pumped(script).await;
        let submits = seen
            .iter()
            .filter(|input| {
                matches!(
                    input,
                    Input::Key(KeyPress {
                        key: Key::Enter,
                        ..
                    })
                )
            })
            .count();
        assert_eq!(
            submits, 0,
            "a newline immediately after the gather cap became submit"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_manual_enter_after_a_capped_paste_still_submits() {
        let mut script = vec![(0, press('x')); crate::surface::BURST_CAP];
        script.push((100, enter()));
        let seen = pumped(script).await;
        assert_eq!(seen.len(), 2);
        assert!(matches!(&seen[0], Input::Paste(text) if text.len() == crate::surface::BURST_CAP));
        assert_eq!(seen[1], Input::Key(KeyPress::plain(Key::Enter)));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_capped_paste_keeps_all_chunks_and_does_not_start_a_turn() {
        let text = format!("{}\n第二行\n", "x".repeat(crate::surface::BURST_CAP));
        let script = text
            .chars()
            .map(|c| (0, if c == '\n' { enter() } else { press(c) }))
            .collect();
        let seen = pumped(script).await;
        let (host, tui) = assemble(Headless::new(80, 24));
        for input in seen {
            let Input::Paste(text) = input else {
                panic!("paste leaked a key")
            };
            tui.act(Action::Paste(text), &tui.client);
        }
        let moment = host.moment.read().unwrap();
        assert_eq!(
            crate::moment::expand_pastes(&moment.input, moment.pastes.as_slice()),
            text
        );
        assert!(!moment.pending_working && !moment.turn_open);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn native_terminal_pastes_preserve_unicode_and_newlines_without_submitting() {
        let text = "中文粘贴🙂\n第二行 e\u{301}\n第三行内容\n";
        for script in [
            vec![(0, Event::Paste(text.replace('\n', "\r\n")))],
            text.chars()
                .map(|c| (0, if c == '\n' { enter() } else { press(c) }))
                .collect(),
        ] {
            let seen = pumped_with(script, true).await;
            assert_eq!(seen.len(), 1, "a paste must not leak Enter key events");
            let (host, tui) = assemble(Headless::new(80, 24));
            for input in seen {
                let Input::Paste(pasted) = input else {
                    panic!("paste became keystrokes")
                };
                tui.act(Action::Paste(pasted), &tui.client);
            }
            let moment = host.moment.read().unwrap();
            assert_eq!(
                crate::moment::expand_pastes(&moment.input, moment.pastes.as_slice()),
                text
            );
            assert!(!moment.pending_working);
            assert!(!moment.turn_open);
        }
    }

    /// Zero-gap scripts check event ordering, not a wall-clock threshold.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn chinese_first_character_can_be_erased_after_burst_with_shift_and_repeat() {
        use crossterm::event::KeyEventKind;
        for (code, mods, kind) in [
            (KeyCode::Backspace, KeyModifiers::NONE, KeyEventKind::Press),
            (KeyCode::Backspace, KeyModifiers::SHIFT, KeyEventKind::Press),
            (KeyCode::Backspace, KeyModifiers::NONE, KeyEventKind::Repeat),
            (
                KeyCode::Backspace,
                KeyModifiers::SHIFT,
                KeyEventKind::Repeat,
            ),
            (
                KeyCode::Char('h'),
                KeyModifiers::CONTROL,
                KeyEventKind::Repeat,
            ),
        ] {
            let mut erase = KeyEvent::new(code, mods);
            erase.kind = kind;
            let mut release = KeyEvent::new(KeyCode::Char('中'), KeyModifiers::NONE);
            release.kind = KeyEventKind::Release;
            let seen = pumped(vec![
                (0, press('中')),
                (0, Event::Key(release)),
                (0, press('文')),
                (0, Event::Key(erase)),
                (0, Event::Key(erase)),
                (0, Event::Key(erase)),
                (0, press('字')),
            ])
            .await;
            assert_eq!(seen.len(), 6, "{erase:?}: {seen:?}");
            let (host, tui) = assemble(Headless::new(60, 24));
            let keys = Keys::new();
            keys.add(&crate::keymap::Default_).unwrap();
            for (input, expected) in seen.into_iter().zip(["中", "中文", "中", "", "", "字"]) {
                let Input::Key(press) = input else {
                    panic!("typing became a paste")
                };
                let action = keys.resolve(press).expect("editing key must be bound");
                assert!(!tui.act(action, &tui.client));
                let m = host.moment.read().unwrap();
                assert_eq!(m.input, expected, "{erase:?}");
                assert_eq!(m.caret, expected.len());
                assert!(!m.pending_working);
                assert!(!m.turn_open);
            }
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn buffered_chinese_paste_precedes_backspace_and_repeat_across_newline() {
        use crossterm::event::KeyEventKind;
        let text = "中文\n后文";
        let erase = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        let mut repeated = erase;
        repeated.kind = KeyEventKind::Repeat;
        let mut script: Vec<_> = text
            .chars()
            .map(|c| (0, if c == '\n' { enter() } else { press(c) }))
            .collect();
        script.push((0, Event::Key(erase)));
        script.extend((0..4).map(|_| (0, Event::Key(repeated))));
        let seen = pumped(script).await;
        assert_eq!(seen.first(), Some(&Input::Paste(text.into())));
        assert_eq!(seen.len(), 6);
        let (host, tui) = assemble(Headless::new(60, 24));
        let keys = Keys::new();
        keys.add(&crate::keymap::Default_).unwrap();
        for (input, expected) in
            seen.into_iter()
                .zip([text, "中文\n后", "中文\n", "中文", "中", ""])
        {
            let action = match input {
                Input::Paste(text) => Action::Paste(text),
                Input::Key(press) => keys.resolve(press).expect("erase key"),
                other => panic!("unexpected input {other:?}"),
            };
            tui.act(action, &tui.client);
            let m = host.moment.read().unwrap();
            assert_eq!(m.input, expected);
            assert_eq!(m.caret, expected.len());
            assert!(!m.pending_working);
        }
    }

    fn arrow(up: bool) -> Event {
        Event::Key(KeyEvent::new(
            if up { KeyCode::Up } else { KeyCode::Down },
            KeyModifiers::NONE,
        ))
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn isolated_wheel_arrows_never_become_history_keys_in_browser_or_hishell() {
        assert_eq!(
            pumped_with_scroll(
                vec![(0, arrow(true)), (35, arrow(false)), (35, arrow(true))],
                true,
                true
            )
            .await,
            vec![
                Input::ArrowBurst { up: true, n: 1 },
                Input::ArrowBurst { up: false, n: 1 },
                Input::ArrowBurst { up: true, n: 1 }
            ]
        );
        assert_eq!(
            pumped_with_scroll(vec![(0, arrow(true))], false, true).await,
            vec![Input::Key(KeyPress::plain(Key::Up))],
            "a terminal reporting real mouse events keeps keyboard arrows"
        );
        assert_eq!(
            pumped_with_scroll(
                vec![
                    (
                        0,
                        Event::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL))
                    ),
                    (
                        0,
                        Event::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL))
                    ),
                ],
                true,
                true,
            )
            .await,
            vec![
                Input::Key(KeyPress::ctrl('p')),
                Input::Key(KeyPress::ctrl('n'))
            ],
            "explicit history shortcuts remain keyboard input"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn editing_arrow_repeats_keep_the_pointer_handoff_routing() {
        use crossterm::event::KeyEventKind;
        let Event::Key(mut repeated) = arrow(true) else {
            unreachable!()
        };
        repeated.kind = KeyEventKind::Repeat;
        let script = vec![
            (0, arrow(true)),
            (0, Event::Key(repeated)),
            (0, Event::Key(repeated)),
        ];
        assert_eq!(
            pumped_with(script.clone(), false).await,
            vec![Input::Key(KeyPress::plain(Key::Up)); 3]
        );
        assert_eq!(
            pumped_with(script, true).await,
            vec![Input::ArrowBurst { up: true, n: 3 }]
        );
    }

    /// **The wheel, turned into arrows by the terminal.** With the pointer
    /// handed back, a notch is the same arrow several times in one write —
    /// gathered into one burst. Lone arrows retain keyboard semantics, so
    /// input history remains reachable with native mouse mode. With the pointer ours an
    /// arrow is a key and nothing waits for a second one.
    #[tokio::test]
    async fn arrows_the_wheel_sent_are_one_burst_only_while_the_pointer_is_handed_back() {
        let notch = || vec![(0, arrow(true)), (0, arrow(true)), (0, arrow(true))];
        assert_eq!(
            pumped_with(notch(), true).await,
            vec![Input::ArrowBurst { up: true, n: 3 }]
        );
        assert_eq!(
            pumped_with(notch(), false).await,
            vec![Input::Key(KeyPress::plain(Key::Up)); 3],
            "the pointer is ours: the wheel is a mouse event, and these are keys"
        );
        // A keyboard press (including ordinary key repeat) must remain a key
        // over SSH/native mouse mode. A lone wheel arrow is indistinguishable:
        // prioritize composer navigation rather than disabling input history.
        for up in [true, false] {
            assert_eq!(
                pumped_with(vec![(0, arrow(up)), (35, arrow(up))], true).await,
                vec![Input::Key(KeyPress::plain(if up { Key::Up } else { Key::Down })); 2]
            );
        }
        // The wheel reversed: the first arrow of the other way ends the burst,
        // and is itself looked at again — the start of the next burst, not one
        // lone ↑ let through to the composer.
        assert_eq!(
            pumped_with(
                vec![
                    (0, arrow(false)),
                    (0, arrow(false)),
                    (0, arrow(true)),
                    (0, arrow(true))
                ],
                true
            )
            .await,
            vec![
                Input::ArrowBurst { up: false, n: 2 },
                Input::ArrowBurst { up: true, n: 2 }
            ]
        );
        // What follows a burst keeps its place behind it.
        assert_eq!(
            pumped_with(
                vec![(0, arrow(false)), (0, arrow(false)), (0, press('x'))],
                true
            )
            .await,
            vec![
                Input::ArrowBurst { up: false, n: 2 },
                Input::Key(KeyPress::ch('x'))
            ]
        );
    }

    /// **The bug this exists for.** A terminal with no bracketed paste replays
    /// a paste as keystrokes, and every newline in it is the Enter key — so
    /// pasting three lines sent three messages, one per line, with nothing to
    /// undo them from the composer.
    #[tokio::test]
    async fn a_paste_replayed_as_keystrokes_arrives_as_one_paste() {
        // Real pasted lines. Not `a\nb\nc` — that is three lines averaging one
        // character, which is an IME's candidates and is excluded on purpose
        // (see `surface::is_paste_burst`). Writing the fixture that way is how
        // this judgement first went red, and it was right to.
        let text = "one\ntwo\nthree";
        let script: Vec<(u64, Event)> = text
            .chars()
            .map(|c| (0u64, if c == '\n' { enter() } else { press(c) }))
            .collect();
        assert_eq!(
            pumped(script).await,
            vec![Input::Paste(text.into())],
            "one paste, not thirteen keystrokes — and not three submits"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn windows_paste_keeps_committed_unicode_symbols_and_spaces_exactly() {
        use crossterm::event::KeyEventKind;
        let text = "【验证】✅一致 px 53:16 |  推断:Int64  |  悬停:Int64\n❌❓⚠️⏭😀";
        // The Windows parser normalizes an Alt-release text commit to Press.
        // Genuine key-up events must still be ignored, without duplicating text.
        let script = text
            .chars()
            .flat_map(|c| {
                let Event::Key(key) = (if c == '\n' { enter() } else { press(c) }) else {
                    unreachable!()
                };
                let mut release = key;
                release.kind = KeyEventKind::Release;
                [(0, Event::Key(key)), (0, Event::Key(release))]
            })
            .collect();
        let seen = pumped(script).await;
        assert_eq!(seen, vec![Input::Paste(text.into())]);
        let (host, tui) = assemble(Headless::new(80, 24));
        tui.act(Action::Paste(text.into()), &tui.client);
        let m = host.moment.read().unwrap();
        assert_eq!(m.input, text);
        assert!(!m.turn_open);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn windows_paste_releases_do_not_split_lines_into_submits() {
        use crossterm::event::KeyEventKind;
        let text =
            "因此从代码看，不需要额外修复。标记里的 #xxx\n不是剪贴板内容编号，而是本次粘贴的编号。";
        let script = text
            .chars()
            .flat_map(|c| {
                let Event::Key(key) = (if c == '\n' { enter() } else { press(c) }) else {
                    unreachable!()
                };
                let mut release = key;
                release.kind = KeyEventKind::Release;
                [(0, Event::Key(key)), (0, Event::Key(release))]
            })
            .collect();
        let seen = pumped(script).await;
        assert_eq!(seen, vec![Input::Paste(text.into())]);
        let (host, tui) = assemble(Headless::new(80, 24));
        for input in seen {
            let Input::Paste(text) = input else {
                panic!("paste leaked a key")
            };
            tui.act(Action::Paste(text), &tui.client);
        }
        let m = host.moment.read().unwrap();
        assert_eq!(m.input, text);
        assert!(!m.turn_open);
        assert!(!m.pending_working);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn windows_releases_preserve_typed_enter_and_fold_large_pastes() {
        use crossterm::event::KeyEventKind;
        let with_releases = |script: Vec<(u64, Event)>| {
            script
                .into_iter()
                .flat_map(|(gap, event)| {
                    let Event::Key(key) = event else {
                        unreachable!()
                    };
                    let mut release = key;
                    release.kind = KeyEventKind::Release;
                    [(gap, Event::Key(key)), (0, Event::Key(release))]
                })
                .collect()
        };
        assert_eq!(
            pumped(with_releases(vec![
                (0, press('h')),
                (60, press('i')),
                (60, enter())
            ]))
            .await,
            vec![
                Input::Key(KeyPress::ch('h')),
                Input::Key(KeyPress::ch('i')),
                Input::Key(KeyPress::plain(Key::Enter))
            ]
        );
        let text = "第一行内容\n第二行内容\n第三行内容\n第四行内容\n第五行内容";
        let seen = pumped(with_releases(
            text.chars()
                .map(|c| (0, if c == '\n' { enter() } else { press(c) }))
                .collect(),
        ))
        .await;
        assert_eq!(seen, vec![Input::Paste(text.into())]);
        let (host, tui) = assemble(Headless::new(80, 24));
        tui.act(Action::Paste(text.into()), &tui.client);
        let m = host.moment.read().unwrap();
        assert_eq!(m.input, "[Pasted #1 +5 lines]");
        assert_eq!(
            crate::moment::expand_pastes(&m.input, m.pastes.as_slice()),
            text
        );
        assert!(!m.pending_working);
    }

    /// And the failure that would be worse: typing `hi` then Enter has to stay
    /// three keystrokes, or a fast typist can no longer send anything.
    #[tokio::test]
    async fn typing_a_line_and_pressing_enter_is_still_three_keystrokes() {
        let seen = pumped(vec![(0, press('h')), (60, press('i')), (60, enter())]).await;
        assert_eq!(
            seen,
            vec![
                Input::Key(KeyPress::ch('h')),
                Input::Key(KeyPress::ch('i')),
                Input::Key(KeyPress::plain(Key::Enter)),
            ],
            "typed at a human's pace, nothing is gathered"
        );
    }

    /// A run with no newline is left as the keystrokes it was, however fast:
    /// typing it does no harm, and gathering it would swallow a `/` that was
    /// about to open the menu.
    #[tokio::test]
    async fn a_fast_run_with_no_newline_is_still_keystrokes() {
        let seen = pumped(vec![(0, press('a')), (0, press('b')), (0, press('c'))]).await;
        assert_eq!(
            seen,
            vec![
                Input::Key(KeyPress::ch('a')),
                Input::Key(KeyPress::ch('b')),
                Input::Key(KeyPress::ch('c')),
            ]
        );
    }

    /// What ends a burst is passed on, not eaten: Escape in the middle of a
    /// paste is a person stopping it, and it has to arrive.
    #[tokio::test]
    async fn the_key_that_ended_a_burst_still_arrives() {
        let stop = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let seen = pumped(vec![
            (0, press('a')),
            (0, enter()),
            (0, press('b')),
            (0, stop),
        ])
        .await;
        assert_eq!(
            seen,
            vec![
                Input::Paste("a\nb".into()),
                Input::Key(KeyPress::plain(Key::Esc)),
            ]
        );
    }
}

#[cfg(test)]
mod provider_probe_tests {
    use super::*;
    use crate::providers::{AccountDraft, ModelDraft, ProbeFuture, Providers, ProvidersView, Step};
    use crate::surface::{Key, KeyPress};
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};

    #[derive(Default)]
    struct Connects {
        saved: std::sync::atomic::AtomicBool,
        fail: std::sync::atomic::AtomicBool,
        models: std::sync::Mutex<Vec<ModelDraft>>,
        /// Fill in model metadata off the frame, the way a port that asks a
        /// catalog does — so an add is still on its way when the test acts.
        slow: std::sync::atomic::AtomicBool,
        /// How many checks the screen asked for.
        probes: std::sync::atomic::AtomicUsize,
    }

    impl Providers for Connects {
        fn rows(&self) -> ProvidersView {
            use crate::providers::{AccountRow, Protocol};
            let configured = self.saved.load(std::sync::atomic::Ordering::SeqCst);
            ProvidersView::new(
                vec![AccountRow {
                    id: "deepseek".into(),
                    label: "DeepSeek".into(),
                    protocol: "OpenAI".into(),
                    endpoint: "https://api.deepseek.com/v1".into(),
                    models: 0,
                    configured,
                    has_key: configured,
                    managed: false,
                }],
                // What it was given, so an added model is on the page.
                self.models
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|draft| crate::providers::ModelRow {
                        id: format!("deepseek/{}", draft.model),
                        account: "deepseek".into(),
                        model: draft.model.clone(),
                        window: draft.window.unwrap_or(128_000),
                        max_tokens: draft.max_tokens,
                        vision: draft.vision,
                        effort: draft.effort.clone(),
                        levels: draft.levels.clone().unwrap_or_default(),
                        current: false,
                        managed: false,
                        alias: None,
                        desc: None,
                        alias_en: None,
                        desc_en: None,
                    })
                    .collect(),
                vec![Protocol {
                    id: "openai-compatible".into(),
                    label: "OpenAI".into(),
                    endpoint: None,
                    needs_key: true,
                }],
                vec!["low".into(), "high".into(), "max".into()],
            )
        }
        fn add_account(&self, draft: &AccountDraft) -> Result<String, String> {
            assert_eq!(draft.key.as_deref(), Some("sk-private"));
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("write failed".into());
            }
            self.saved.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok("deepseek".into())
        }
        fn edit_account(&self, _: &str, _: &AccountDraft) -> Result<(), String> {
            Ok(())
        }
        fn delete_account(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn add_model(&self, draft: &ModelDraft) -> Result<String, String> {
            self.models.lock().unwrap().push(draft.clone());
            Ok(format!("deepseek/{}", draft.model))
        }
        fn add_models(&self, drafts: &[ModelDraft]) -> Result<Vec<String>, String> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("write failed".into());
            }
            self.models.lock().unwrap().extend_from_slice(drafts);
            Ok(drafts
                .iter()
                .map(|draft| format!("deepseek/{}", draft.model))
                .collect())
        }
        fn edit_model(&self, _: &str, _: &ModelDraft) -> Result<(), String> {
            Ok(())
        }
        fn delete_model(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn probe(&self, _: &str, _: Option<&str>) -> Option<ProbeFuture> {
            self.probes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(Box::pin(async { (String::new(), true) }))
        }
        fn enrich_models(
            &self,
            drafts: &[ModelDraft],
        ) -> Option<crate::providers::EnrichModelsFuture> {
            if !self.slow.load(std::sync::atomic::Ordering::SeqCst) {
                return None;
            }
            let drafts = drafts.to_vec();
            Some(Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                drafts
            }))
        }
        fn discover(&self, _: &str) -> Option<crate::providers::DiscoverFuture> {
            Some(Box::pin(async {
                Ok(vec![crate::providers::Discovered {
                    id: "flash".into(),
                    window: Some(1048576),
                    max_tokens: Some(393216),
                    vision: Some(true),
                    effort: Some("high".into()),
                    levels: Some(vec!["low".into(), "high".into(), "max".into()]),
                    ..Default::default()
                }])
            }))
        }
    }

    fn open_connect(host: &Host, port: &Connects) {
        let mut m = host.moment.write().unwrap();
        m.providers = port.rows();
        m.providers_panel = Some(crate::providers::Panel::new());
    }

    fn flash() -> crate::providers::Discovered {
        crate::providers::Discovered {
            id: "flash".into(),
            window: Some(1048576),
            ..Default::default()
        }
    }

    fn panel(host: &Host) -> crate::providers::Panel {
        host.moment
            .read()
            .unwrap()
            .providers_panel
            .clone()
            .expect("the panel is up")
    }

    /// The row the cursor is on, as the panel lists it.
    fn pointed(host: &Host) -> Option<crate::providers::Listed> {
        let m = host.moment.read().unwrap();
        let panel = m.providers_panel.as_ref()?;
        m.providers.listed(panel).get(panel.cursor).copied()
    }

    /// Wait until the screen's own channel says `until` happened, handing
    /// back what else woke it on the way.
    async fn wait_for(
        woken: &mut mpsc::UnboundedReceiver<Wake>,
        mut until: impl FnMut(&Wake) -> bool,
    ) -> Wake {
        loop {
            let woke = tokio::time::timeout(std::time::Duration::from_secs(5), woken.recv())
                .await
                .expect("woken in time")
                .expect("channel open");
            if until(&woke) {
                return woke;
            }
        }
    }

    /// Wait for an add's metadata and hand it to the screen, the way its loop
    /// does.
    async fn enriched(tui: &Tui, woken: &mut mpsc::UnboundedReceiver<Wake>) {
        let Wake::ProviderModelsEnriched {
            original,
            drafts,
            before,
            after,
            session,
            generation,
            claim,
        } = wait_for(woken, |w| matches!(w, Wake::ProviderModelsEnriched { .. })).await
        else {
            unreachable!()
        };
        tui.models_enriched(original, drafts, before, after, session, generation, claim);
    }

    async fn switched(
        woken: &mut mpsc::UnboundedReceiver<Wake>,
    ) -> (ProviderClaim, String, String, SwitchResult) {
        let Wake::ProviderSwitched {
            claim,
            account,
            id,
            result,
        } = wait_for(woken, |w| matches!(w, Wake::ProviderSwitched { .. })).await
        else {
            unreachable!()
        };
        (claim, account, id, result)
    }

    /// Open the panel again: a new opening, with its own number. (The test
    /// screen mounts no providers view, so it is put up the way `open_connect`
    /// puts it up.)
    fn reopen(host: &Host) {
        let mut m = host.moment.write().unwrap();
        m.providers_panel = Some(crate::providers::Panel {
            instance: 99,
            ..crate::providers::Panel::new()
        });
    }

    fn pro() -> crate::providers::Discovered {
        crate::providers::Discovered {
            id: "pro".into(),
            ..Default::default()
        }
    }

    /// No model to talk to: the first Enter on a server row is 「添加并使用」,
    /// and it takes the only claim — the next row only adds, and the switch is
    /// the first one's whichever write lands first.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_page_without_a_model_offers_add_and_use_once() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        port.slow.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.moment.write().unwrap().model_setup_required = true;
        host.enter_provider_detail("deepseek", Some(vec![flash(), pro()]));
        tui.refresh_providers();
        assert!(panel(&host).auto_use, "the footer can say 添加并使用");
        tui.run_providers_key(KeyPress::plain(Key::Enter)); // flash: add and use
        assert!(!tui.client.auto_use_free(), "claimed when sent");
        let p = panel(&host);
        assert!(!p.auto_use, "the next row only adds");
        assert_eq!(
            p.awaiting_switch.as_ref().map(|a| a.2.as_str()),
            Some("flash")
        );
        tui.run_providers_key(KeyPress::plain(Key::Enter)); // pro: only adds
        enriched(&tui, &mut woken).await;
        enriched(&tui, &mut woken).await;
        assert_eq!(port.models.lock().unwrap().len(), 2);
        let (_, _, id, _) = switched(&mut woken).await;
        assert_eq!(id, "deepseek/flash");
    }

    /// A switch refused after its model was saved leaves the page up, on the
    /// added row, saying why; Enter there switches once and adds nothing.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_refused_switch_rests_on_the_added_row_and_enter_only_switches() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.moment.write().unwrap().model_setup_required = true;
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.refresh_providers();
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        assert_eq!(port.models.lock().unwrap().len(), 1);
        let (claim, account, id, _) = switched(&mut woken).await;
        // The command was queued and the host then refused it.
        let refused = SwitchResult {
            model: Err("the host refused".into()),
            effort: None,
        };
        tui.provider_switched(&claim, &account, &id, refused);
        assert!(host.providers_open(), "refused: the page stays");
        assert_eq!(
            panel(&host).switch_error,
            Some(("deepseek/flash".into(), "the host refused".into()))
        );
        assert!(matches!(
            pointed(&host),
            Some(crate::providers::Listed::Configured(_))
        ));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        let Wake::Chose(Some(line)) = wait_for(&mut woken, |w| matches!(w, Wake::Chose(_))).await
        else {
            unreachable!()
        };
        assert_eq!(line, "/model deepseek/flash");
        assert_eq!(port.models.lock().unwrap().len(), 1, "nothing added again");
    }

    /// 添加并使用 A → close → reopen: the claim is still A's, so B only adds;
    /// then the person switches to B themselves, and A, landing last, is saved
    /// but does not take the session back.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_explicit_switch_takes_back_a_claim_that_outlived_its_panel() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        port.slow.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.moment.write().unwrap().model_setup_required = true;
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.refresh_providers();
        tui.run_providers_key(KeyPress::plain(Key::Enter)); // ① A: add and use
        let first = panel(&host).instance;
        host.close_providers(); // ②
        reopen(&host); // ③
        assert_ne!(panel(&host).instance, first);
        host.enter_provider_detail("deepseek", Some(vec![pro()]));
        tui.refresh_providers();
        assert!(
            !panel(&host).auto_use,
            "the claim is still A's: B only adds"
        );
        // ④ The person switches themselves — what `/model` does on success.
        tui.client.revoke_auto_use();
        // ⑤ A lands.
        enriched(&tui, &mut woken).await;
        assert_eq!(port.models.lock().unwrap().len(), 1, "A is saved");
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        while let Ok(woke) = woken.try_recv() {
            assert!(
                !matches!(woke, Wake::ProviderSwitched { .. } | Wake::Chose(_)),
                "A did not take the session back"
            );
        }
    }

    /// A late answer for an earlier opening of the panel never closes or moves
    /// the one up now: a half-typed form survives, keystrokes and all.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_late_switch_answer_leaves_another_panel_alone() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.moment.write().unwrap().model_setup_required = true;
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.refresh_providers();
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        let (claim, account, id, result) = switched(&mut woken).await;
        // The person left while it was switching and is now editing the
        // connection in a new opening of the panel.
        host.close_providers();
        reopen(&host);
        host.enter_provider_detail("deepseek", Some(vec![]));
        tui.run_providers_key(KeyPress::ctrl('e'));
        assert!(host.provider_form_open());
        host.providers_paste("sk-half");
        let before = panel(&host);
        for result in [
            result,
            SwitchResult {
                model: Ok("switched".into()),
                effort: Some(Ok(String::new())),
            },
        ] {
            tui.provider_switched(&claim, &account, &id, result);
            assert!(host.providers_open());
            let after = panel(&host);
            assert_eq!(
                (&after.form, after.cursor, &after.query, &after.screen),
                (&before.form, before.cursor, &before.query, &before.screen),
                "form, cursor and draft untouched"
            );
        }
    }

    /// Review: the claim must stay used while its switch runs. A's write
    /// landed and its switch is on its way; the panel refreshes; B still only
    /// adds — and stays so once A switched, until the person has a model.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_running_switch_keeps_the_claim_used() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.moment.write().unwrap().model_setup_required = true;
        host.enter_provider_detail("deepseek", Some(vec![flash(), pro()]));
        tui.refresh_providers();
        tui.run_providers_key(KeyPress::plain(Key::Enter)); // A: written, switching
        assert_eq!(port.models.lock().unwrap().len(), 1);
        tui.refresh_providers();
        assert!(!panel(&host).auto_use, "A's switch is running: not free");
        tui.run_providers_key(KeyPress::plain(Key::Enter)); // B
        let (claim, account, id, _) = switched(&mut woken).await;
        assert_eq!(id, "deepseek/flash", "the only switch is A's");
        tui.provider_switched(
            &claim,
            &account,
            &id,
            SwitchResult {
                model: Ok("switched".into()),
                effort: Some(Ok(String::new())),
            },
        );
        assert!(!host.providers_open(), "switched: the waiting panel closes");
        reopen(&host);
        tui.refresh_providers();
        assert!(!tui.client.auto_use_free(), "used up");
        assert!(!panel(&host).auto_use, "used up while still recovering");
        // The person has a model again: the next time they lose it, it is free.
        host.moment.write().unwrap().model_setup_required = false;
        tui.refresh_providers();
        assert!(tui.client.auto_use_free());
    }

    /// Review (reproduced by the other reviewer): waiting on A's switch, the
    /// person opens the connection form on the same page and types; A's
    /// success then leaves the form, its fields and its key alone.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_switch_answer_never_closes_a_form_opened_while_it_waited() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.moment.write().unwrap().model_setup_required = true;
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.refresh_providers();
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        let (claim, account, id, _) = switched(&mut woken).await;
        // Same opening, same page: walk to the connection row and edit it.
        tui.run_providers_key(KeyPress::plain(Key::Home));
        tui.run_providers_key(KeyPress::ctrl('e'));
        assert!(host.provider_form_open());
        host.providers_paste("sk-half");
        let before = panel(&host);
        tui.provider_switched(
            &claim,
            &account,
            &id,
            SwitchResult {
                model: Ok("switched".into()),
                effort: Some(Ok(String::new())),
            },
        );
        assert!(
            host.providers_open() && host.provider_form_open(),
            "the form stays"
        );
        let after = panel(&host);
        assert_eq!(after.form, before.form, "fields and key length untouched");
        assert_eq!(after.awaiting_switch, None, "no longer waited on");
    }

    /// Review: the in-flight guard has to outlive the panel. A's write is on
    /// its way; the panel is closed and opened again; A still says 添加中… and
    /// a second Enter on it sends nothing.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_reopened_panel_still_refuses_a_row_being_added() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        port.slow.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        host.close_providers();
        reopen(&host);
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.refresh_providers();
        assert!(panel(&host)
            .adding
            .contains(&("deepseek".into(), "flash".into())));
        assert!(matches!(
            pointed(&host),
            Some(crate::providers::Listed::Available(_))
        ));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        enriched(&tui, &mut woken).await;
        assert_eq!(port.models.lock().unwrap().len(), 1);
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        while let Ok(woke) = woken.try_recv() {
            assert!(
                !matches!(woke, Wake::ProviderModelsEnriched { .. }),
                "no second add was sent"
            );
        }
        assert!(panel(&host).adding.is_empty(), "settled once it landed");
    }

    /// Review: a run of adds on a page checks the account once — for its
    /// first model — not once per model.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_run_of_adds_checks_the_account_once() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, _woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.enter_provider_detail("deepseek", Some(vec![flash(), pro()]));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        assert_eq!(port.models.lock().unwrap().len(), 2);
        assert_eq!(port.probes.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Review (reproduced): waiting on A's switch, the person picks the
    /// reasoning level of another added model on the same page; A's success
    /// leaves that picker — and the panel — where they are.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_switch_answer_never_closes_another_models_level_picker() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        port.models.lock().unwrap().push(ModelDraft {
            account: "deepseek".into(),
            model: "reasoner".into(),
            levels: Some(vec!["low".into(), "high".into()]),
            ..Default::default()
        });
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.moment.write().unwrap().model_setup_required = true;
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.refresh_providers();
        tui.run_providers_key(KeyPress::plain(Key::End));
        tui.run_providers_key(KeyPress::plain(Key::Up));
        assert!(matches!(
            pointed(&host),
            Some(crate::providers::Listed::Available(_))
        ));
        tui.run_providers_key(KeyPress::plain(Key::Enter)); // A: add and use
        let (claim, account, id, _) = switched(&mut woken).await;
        // To the added reasoner, and into its levels.
        tui.run_providers_key(KeyPress::plain(Key::Home));
        tui.run_providers_key(KeyPress::plain(Key::Down));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        assert!(panel(&host).efforts.is_some(), "choosing a level");
        tui.provider_switched(
            &claim,
            &account,
            &id,
            SwitchResult {
                model: Ok("switched".into()),
                effort: Some(Ok(String::new())),
            },
        );
        assert!(host.providers_open(), "the panel stays");
        assert!(panel(&host).efforts.is_some(), "and so does the picker");
    }

    /// Review (reproduced): A's add is on its way; the panel is closed and
    /// opened again; Ctrl+E on A opens nothing, so no second write is sent.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn ctrl_e_on_a_row_being_added_sends_nothing_after_a_reopen() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        port.slow.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        host.close_providers();
        reopen(&host);
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.refresh_providers();
        tui.run_providers_key(KeyPress::ctrl('e'));
        assert!(!host.provider_form_open(), "no form for a row on its way");
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        enriched(&tui, &mut woken).await;
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        while let Ok(woke) = woken.try_recv() {
            assert!(
                !matches!(woke, Wake::ProviderModelsEnriched { .. }),
                "no second add was sent"
            );
        }
        assert_eq!(port.models.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_refused_level_after_a_good_switch_says_the_switch_happened() {
        // What `/model` said, alias and host note included, stays as it was;
        // the refused level is one more line about the level alone.
        let switched = "模型 → DeepSeek Flash\nnot kept after restart".to_string();
        let (said, refused) = switch_said(&SwitchResult {
            model: Ok(switched.clone()),
            effort: Some(Err("max is not offered".into())),
        });
        assert!(refused);
        assert_eq!(
            said,
            format!(
                "{switched}\n{}",
                t(Msg::ProviderEffortFailed {
                    why: "max is not offered"
                })
            )
        );
        assert_eq!(
            said.matches("DeepSeek Flash").count(),
            1,
            "named once: {said}"
        );
        // A level set with the host's note keeps the note.
        let (said, refused) = switch_said(&SwitchResult {
            model: Ok("model set".into()),
            effort: Some(Ok("effort set\nnot kept after restart".into())),
        });
        assert!(!refused);
        assert!(said.contains("model set") && said.contains("not kept after restart"));
    }

    /// Connecting an account lands on its page with what its endpoint lists,
    /// and one Enter there adds one model — saved, not switched to.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_connection_lands_on_its_page_and_one_enter_adds_one_model() {
        let port = Arc::new(Connects::default());
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        tui.run_providers_key(KeyPress::plain(Key::Enter)); // the unconfigured offer
        tui.surface.copy("sk-private\r\n");
        assert!(tui.run_providers_key(KeyPress::ctrl('v')));
        assert!(host.moment.read().unwrap().input.is_empty());
        tui.run_providers_key(KeyPress::plain(Key::Enter)); // save the connection
        assert!(port.saved.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            panel(&host).screen,
            crate::providers::Screen::Detail("deepseek".into())
        );
        // The listing arrives off the frame; the page then rests on the first
        // model to add.
        for _ in 0..4 {
            if matches!(pointed(&host), Some(crate::providers::Listed::Available(_))) {
                break;
            }
            wait_for(&mut woken, |w| matches!(w, Wake::Fact)).await;
        }
        assert!(matches!(
            pointed(&host),
            Some(crate::providers::Listed::Available(_))
        ));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        let models = port.models.lock().unwrap().clone();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].model, "flash");
        assert_eq!(models[0].window, Some(1048576));
        assert_eq!(models[0].max_tokens, Some(393216));
        assert!(
            !models[0].use_now && !models[0].default,
            "added, not switched to"
        );
        assert!(host.providers_open(), "the page stays up for the next one");
        assert!(panel(&host).adding.is_empty());
        while let Ok(woke) = woken.try_recv() {
            assert!(!matches!(woke, Wake::Chose(_)), "no switch was sent");
        }
    }

    /// A listing asked for a connection that has since been saved again is
    /// not the new connection's: it cannot fill its page.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_listing_for_a_replaced_connection_is_dropped() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, _, _) = screen_with(port.clone());
        open_connect(&host, &port);
        assert!(host.enter_provider_detail("deepseek", None).is_some());
        let old = host.provider_listing_request("deepseek").unwrap();
        let again = host.provider_account_changed("deepseek", false);
        assert!(
            matches!(again, Some(Step::Discover { .. })),
            "the page asks again"
        );
        let new = host.provider_listing_request("deepseek").unwrap();
        assert_ne!(old, new);
        assert!(!host.providers_discovered("deepseek", old, Ok(vec![flash()])));
        assert!(host.providers_discovered("deepseek", new, Ok(vec![])));
        let panel = panel(&host);
        assert_eq!(
            panel.discovery["deepseek"].state,
            crate::providers::DiscoveryState::Ready(vec![])
        );
    }

    /// Deleting an account takes its page back to the list and asks nothing.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn deleting_an_account_leaves_its_page_without_asking_again() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, _, _) = screen_with(port.clone());
        open_connect(&host, &port);
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        assert_eq!(host.provider_account_changed("deepseek", true), None);
        let panel = panel(&host);
        assert_eq!(panel.screen, crate::providers::Screen::Providers);
        assert!(panel.discovery.is_empty());
    }

    /// An add whose connection was saved again, or whose account was deleted,
    /// while its metadata was on its way is dropped — never written, so a
    /// deleted account is not re-created to hold it. Only closing the panel is
    /// no change: a confirmed add still lands.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_late_add_is_dropped_when_its_connection_changed() {
        for (change, written) in [(Some(true), false), (Some(false), false), (None, true)] {
            let port = Arc::new(Connects::default());
            port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
            port.slow.store(true, std::sync::atomic::Ordering::SeqCst);
            let (host, tui, mut woken) = screen_with(port.clone());
            open_connect(&host, &port);
            host.enter_provider_detail("deepseek", Some(vec![flash()]));
            tui.run_providers_key(KeyPress::plain(Key::Enter));
            assert!(port.models.lock().unwrap().is_empty(), "still on its way");
            match change {
                Some(deleted) => {
                    host.provider_account_changed("deepseek", deleted);
                }
                None => {
                    host.close_providers();
                }
            }
            let Wake::ProviderModelsEnriched {
                original,
                drafts,
                before,
                after,
                session,
                generation,
                claim,
            } = wait_for(&mut woken, |w| {
                matches!(w, Wake::ProviderModelsEnriched { .. })
            })
            .await
            else {
                unreachable!()
            };
            tui.models_enriched(original, drafts, before, after, session, generation, claim);
            assert_eq!(
                port.models.lock().unwrap().len(),
                usize::from(written),
                "{change:?}"
            );
        }
    }

    /// A second Enter on a row whose add is on its way is not a second write.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_row_being_added_is_written_once() {
        let port = Arc::new(Connects::default());
        port.saved.store(true, std::sync::atomic::Ordering::SeqCst);
        port.slow.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        host.enter_provider_detail("deepseek", Some(vec![flash()]));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        // The cursor moved on to the manual row; walk back and press again.
        tui.run_providers_key(KeyPress::plain(Key::Up));
        assert!(matches!(
            pointed(&host),
            Some(crate::providers::Listed::Available(_))
        ));
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        let Wake::ProviderModelsEnriched {
            original,
            drafts,
            before,
            after,
            session,
            generation,
            claim,
        } = wait_for(&mut woken, |w| {
            matches!(w, Wake::ProviderModelsEnriched { .. })
        })
        .await
        else {
            unreachable!()
        };
        tui.models_enriched(original, drafts, before, after, session, generation, claim);
        assert_eq!(port.models.lock().unwrap().len(), 1);
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        while let Ok(woke) = woken.try_recv() {
            assert!(
                !matches!(woke, Wake::ProviderModelsEnriched { .. }),
                "no second add was sent"
            );
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_failed_connection_write_keeps_the_key_for_retry() {
        let port = Arc::new(Connects::default());
        port.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let (host, tui, mut woken) = screen_with(port.clone());
        open_connect(&host, &port);
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        host.providers_paste("sk-private");
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        assert!(!port.saved.load(std::sync::atomic::Ordering::SeqCst));
        {
            let m = host.moment.read().unwrap();
            let Some(crate::providers::Form::Account(form)) =
                &m.providers_panel.as_ref().unwrap().form
            else {
                panic!("retains form");
            };
            assert_eq!(form.key_len, 10);
            assert!(!format!("{form:?}").contains("sk-private"));
        }
        port.fail.store(false, std::sync::atomic::Ordering::SeqCst);
        tui.run_providers_key(KeyPress::plain(Key::Enter));
        checked(&mut woken).await;
        assert!(port.saved.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// A port that takes every write and answers every check with what it was
    /// asked about — so the test can see which account, and which model, the
    /// screen asked the port to check.
    struct Checked;

    impl Providers for Checked {
        fn rows(&self) -> ProvidersView {
            ProvidersView::default()
        }
        fn add_account(&self, _draft: &AccountDraft) -> Result<String, String> {
            Ok("gw".into())
        }
        fn edit_account(&self, _id: &str, _draft: &AccountDraft) -> Result<(), String> {
            Ok(())
        }
        fn delete_account(&self, _id: &str) -> Result<(), String> {
            Ok(())
        }
        fn add_model(&self, _draft: &ModelDraft) -> Result<String, String> {
            Ok("gw/m".into())
        }
        fn edit_model(&self, _id: &str, _draft: &ModelDraft) -> Result<(), String> {
            Ok(())
        }
        fn delete_model(&self, _id: &str) -> Result<(), String> {
            Ok(())
        }
        fn probe(&self, account: &str, selection: Option<&str>) -> Option<ProbeFuture> {
            let said = format!("checked {account} {}", selection.unwrap_or("-"));
            Some(Box::pin(async move { (said, false) }))
        }
    }

    /// Like `Checked`, but every check passes.
    struct Passes;

    impl Providers for Passes {
        fn rows(&self) -> ProvidersView {
            Checked.rows()
        }
        fn add_account(&self, draft: &AccountDraft) -> Result<String, String> {
            Checked.add_account(draft)
        }
        fn edit_account(&self, id: &str, draft: &AccountDraft) -> Result<(), String> {
            Checked.edit_account(id, draft)
        }
        fn delete_account(&self, id: &str) -> Result<(), String> {
            Checked.delete_account(id)
        }
        fn add_model(&self, draft: &ModelDraft) -> Result<String, String> {
            Checked.add_model(draft)
        }
        fn edit_model(&self, id: &str, draft: &ModelDraft) -> Result<(), String> {
            Checked.edit_model(id, draft)
        }
        fn delete_model(&self, id: &str) -> Result<(), String> {
            Checked.delete_model(id)
        }
        fn probe(&self, _account: &str, _selection: Option<&str>) -> Option<ProbeFuture> {
            Some(Box::pin(async { ("answered".to_string(), true) }))
        }
    }

    fn screen() -> (Arc<Host>, Tui, mpsc::UnboundedReceiver<Wake>) {
        screen_with(Arc::new(Checked))
    }

    fn screen_with(port: Arc<dyn Providers>) -> (Arc<Host>, Tui, mpsc::UnboundedReceiver<Wake>) {
        let (host, tui) = assemble(Headless::new(100, 24));
        let (wake, woken) = mpsc::unbounded_channel();
        *tui.wake.lock().expect("wake poisoned") = Some(wake);
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        let _ = app.context().provide::<ProvidersSvc>(port);
        *tui.ctx.lock().expect("ctx poisoned") = Some(app.context());
        (host, tui, woken)
    }

    /// Everything the conversation holds, as text.
    fn conversation(host: &Arc<Host>) -> String {
        let stream = host.stream.read().expect("stream poisoned");
        stream
            .slots()
            .iter()
            .flat_map(|slot| {
                slot.block()
                    .content
                    .lines(&crate::block::RenderCtx::bare(200))
            })
            .map(|line| line.plain())
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn checked(woken: &mut mpsc::UnboundedReceiver<Wake>) {
        let woke = tokio::time::timeout(std::time::Duration::from_secs(5), woken.recv()).await;
        assert!(
            matches!(woke, Ok(Some(Wake::Fact))),
            "the check landed and said so"
        );
    }

    fn account() -> AccountDraft {
        AccountDraft {
            name: "gw".into(),
            protocol: "openai-compatible".into(),
            endpoint: "https://gw.example.com".into(),
            key: Some("sk".into()),
        }
    }

    /// The tip row: what the person sees over the providers panel.
    fn tip(host: &Arc<Host>) -> Option<(String, bool)> {
        let m = host.moment.read().expect("moment poisoned");
        m.notice.as_ref().map(|n| (n.text.clone(), n.refused))
    }

    /// A failed check is said where the person is looking — the tip row over the
    /// panel, which covers the conversation — and its reason lands in the
    /// conversation, where it stays: the tip row holds one line and fades, and
    /// would have been the only place a wrong base_url was named.
    #[tokio::test]
    async fn a_failed_check_is_flagged_over_the_panel_and_explained_in_the_conversation() {
        let (host, tui, mut woken) = screen();
        tui.apply_provider_step(Step::SaveAccount {
            id: None,
            draft: account(),
            listed: None,
        })
        .expect("the write lands");
        checked(&mut woken).await;
        assert!(
            conversation(&host).contains("checked gw -"),
            "{}",
            conversation(&host)
        );
        assert_eq!(
            tip(&host),
            Some((t(Msg::ProviderProbeFailed).into_owned(), true))
        );
    }

    /// A check that passed says so over the panel and leaves the conversation
    /// alone: every save would otherwise add a line to it.
    #[tokio::test]
    async fn a_passed_check_is_said_over_the_panel_only() {
        let (host, tui, mut woken) = screen_with(Arc::new(Passes));
        tui.apply_provider_step(Step::SaveAccount {
            id: None,
            draft: account(),
            listed: None,
        })
        .expect("the write lands");
        checked(&mut woken).await;
        assert!(
            !conversation(&host).contains("answered"),
            "{}",
            conversation(&host)
        );
        assert_eq!(
            tip(&host),
            Some((t(Msg::ProviderProbePassed).into_owned(), false))
        );
    }

    /// A port whose first check is held until released and then fails, and whose
    /// every later check passes at once — a base_url that timed out, fixed.
    struct SlowThenFixed {
        calls: std::sync::atomic::AtomicUsize,
        release: Arc<tokio::sync::Notify>,
    }

    impl Providers for SlowThenFixed {
        fn rows(&self) -> ProvidersView {
            Checked.rows()
        }
        fn add_account(&self, draft: &AccountDraft) -> Result<String, String> {
            Checked.add_account(draft)
        }
        fn edit_account(&self, id: &str, draft: &AccountDraft) -> Result<(), String> {
            Checked.edit_account(id, draft)
        }
        fn delete_account(&self, id: &str) -> Result<(), String> {
            Checked.delete_account(id)
        }
        fn add_model(&self, draft: &ModelDraft) -> Result<String, String> {
            Checked.add_model(draft)
        }
        fn edit_model(&self, id: &str, draft: &ModelDraft) -> Result<(), String> {
            Checked.edit_model(id, draft)
        }
        fn delete_model(&self, id: &str) -> Result<(), String> {
            Checked.delete_model(id)
        }
        fn probe(&self, _account: &str, _selection: Option<&str>) -> Option<ProbeFuture> {
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                let release = self.release.clone();
                Some(Box::pin(async move {
                    release.notified().await;
                    ("stale failure".to_string(), false)
                }))
            } else {
                Some(Box::pin(async { ("fresh pass".to_string(), true) }))
            }
        }
    }

    /// The first save's check lands after the second save's has passed: it is
    /// dropped. Otherwise a person who fixed the base_url would read "failed" for
    /// a configuration that works, and keep a stale failure in the conversation.
    #[tokio::test]
    async fn a_check_that_lands_after_a_later_save_is_dropped() {
        let release = Arc::new(tokio::sync::Notify::new());
        let (host, tui, mut woken) = screen_with(Arc::new(SlowThenFixed {
            calls: Default::default(),
            release: release.clone(),
        }));
        for _ in 0..2 {
            tui.apply_provider_step(Step::SaveAccount {
                id: Some("gw".into()),
                draft: account(),
                listed: None,
            })
            .expect("the write lands");
        }
        checked(&mut woken).await;
        release.notify_one();
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert!(
            !conversation(&host).contains("stale failure"),
            "{}",
            conversation(&host)
        );
        assert_eq!(
            tip(&host),
            Some((t(Msg::ProviderProbePassed).into_owned(), false))
        );
    }

    /// 选完档位派发出去的是**一条**命令:换模型和设强度同一句,与手打的
    /// 一模一样。分两条是不行的 —— 换模型那条自己会把档位再问一遍
    /// (`Action::PickEffort`),面板刚被那一挑选关上就又弹回来。
    #[tokio::test]
    async fn a_picked_level_goes_out_as_one_command_with_the_model() {
        let (host, tui, mut woken) = screen_with(Arc::new(Checked));
        tui.apply_provider_step(Step::Use {
            id: "glm".into(),
            effort: Some("high".into()),
        })
        .expect("it lands");
        let line = match woken.try_recv() {
            Ok(Wake::Chose(line)) => line,
            Ok(_) => panic!("派发的不是一条命令"),
            Err(error) => panic!("一条都没派发: {error}"),
        };
        assert_eq!(line.as_deref(), Some("/model glm high"));
        assert!(woken.try_recv().is_err(), "只说了一句");
        assert!(!host.providers_open(), "面板收起来了");
    }

    /// A saved model is checked with the model named, so a wrong model name is
    /// caught as well as a wrong address.
    #[tokio::test]
    async fn a_saved_model_is_checked_by_its_selection() {
        let (host, tui, mut woken) = screen();
        tui.apply_provider_step(Step::SaveModel {
            id: None,
            draft: ModelDraft {
                account: "gw".into(),
                model: "m".into(),
                window: None,
                vision: None,
                effort: None,
                levels: None,
                default: false,
                key: None,
                ..Default::default()
            },
        })
        .expect("the write lands");
        checked(&mut woken).await;
        assert!(
            conversation(&host).contains("checked gw gw/m"),
            "{}",
            conversation(&host)
        );
    }

    /// Two accounts sending `deepseek-flash`, and a third model; the file starts
    /// the next session on AtomGit's.
    struct TwoAccounts;

    impl Providers for TwoAccounts {
        fn rows(&self) -> ProvidersView {
            let row =
                |id: &str, account: &str, wire: &str, current: bool| crate::providers::ModelRow {
                    id: id.into(),
                    account: account.into(),
                    model: wire.into(),
                    window: 128_000,
                    max_tokens: None,
                    vision: None,
                    effort: None,
                    levels: Vec::new(),
                    current,
                    managed: false,
                    alias: None,
                    desc: None,
                    alias_en: None,
                    desc_en: None,
                };

            ProvidersView::new(
                Vec::new(),
                vec![
                    row("atomgit/ds", "AtomGit", "deepseek-flash", true),
                    row("taotoken/ds", "TaoToken", "deepseek-flash", false),
                    row("atomgit/glm", "AtomGit", "glm5.3-flash-pro", false),
                ],
                Vec::new(),
                Vec::new(),
            )
        }
        fn add_account(&self, draft: &AccountDraft) -> Result<String, String> {
            Checked.add_account(draft)
        }
        fn edit_account(&self, id: &str, draft: &AccountDraft) -> Result<(), String> {
            Checked.edit_account(id, draft)
        }
        fn delete_account(&self, id: &str) -> Result<(), String> {
            Checked.delete_account(id)
        }
        fn add_model(&self, draft: &ModelDraft) -> Result<String, String> {
            Checked.add_model(draft)
        }
        fn edit_model(&self, id: &str, draft: &ModelDraft) -> Result<(), String> {
            Checked.edit_model(id, draft)
        }
        fn delete_model(&self, id: &str) -> Result<(), String> {
            Checked.delete_model(id)
        }
        fn probe(&self, _account: &str, _selection: Option<&str>) -> Option<ProbeFuture> {
            None
        }
    }

    fn described(tui: &Tui, session: &str, model: &str) {
        tui.client.describe(&AgentDescription {
            session: session.into(),
            model: Some(model.into()),
            ..AgentDescription::default()
        });
    }

    /// The row the providers list says the session on screen is on.
    fn live(tui: &Tui, host: &Arc<Host>) -> Option<String> {
        tui.refresh_providers();
        let m = host.moment.read().expect("moment poisoned");
        m.providers.live_row().map(|row| row.id.clone())
    }

    struct LiveSelection(std::sync::Mutex<Option<String>>);

    #[async_trait]
    impl HostControl for LiveSelection {
        async fn call(
            &self,
            command: HostCommand,
        ) -> Result<HostReply, atomcode_host_api::HostError> {
            assert!(matches!(command, HostCommand::Models { .. }));
            Ok(HostReply::Models {
                models: Vec::new(),
                current: self.0.lock().unwrap().clone(),
            })
        }

        fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
            mpsc::unbounded_channel().1
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn the_live_provider_is_resolved_at_startup_and_after_same_wire_switches() {
        let (host, tui, _woken) = screen_with(Arc::new(TwoAccounts));
        tui.client.follow("lead");
        let control = Arc::new(LiveSelection(std::sync::Mutex::new(Some(
            "taotoken/ds".into(),
        ))));
        let (commands, _commands) = mpsc::unbounded_channel();
        tui.client.connect(commands, control.clone());
        let (wake, mut replies) = mpsc::unbounded_channel();
        *tui.client.history_sink.lock().unwrap() = Some(wake);
        for selected in ["taotoken/ds", "atomgit/ds", "taotoken/ds"] {
            *control.0.lock().unwrap() = Some(selected.into());
            tui.on_event(AgentEvent::Described {
                description: Box::new(AgentDescription {
                    session: "lead".into(),
                    model: Some("deepseek-flash".into()),
                    ..Default::default()
                }),
            });
            assert!(matches!(replies.recv().await, Some(Wake::Fact)));
            assert_eq!(live(&tui, &host).as_deref(), Some(selected));
            described(&tui, "lead", "deepseek-flash");
            assert_eq!(
                live(&tui, &host).as_deref(),
                Some(selected),
                "a refresh keeps the account"
            );
        }
    }

    #[test]
    fn a_late_selection_reply_cannot_overwrite_a_newer_provider() {
        let (host, tui, _woken) = screen_with(Arc::new(TwoAccounts));
        tui.client.follow("lead");
        described(&tui, "lead", "deepseek-flash");
        tui.client
            .view
            .lock()
            .unwrap()
            .sessions
            .get_mut("lead")
            .unwrap()
            .selection_request = Some(2);
        assert!(!tui
            .client
            .accept_model_selection("lead", 1, Some("atomgit/ds".into())));
        assert!(tui
            .client
            .accept_model_selection("lead", 2, Some("taotoken/ds".into())));
        assert!(!tui
            .client
            .accept_model_selection("lead", 1, Some("atomgit/ds".into())));
        assert_eq!(live(&tui, &host).as_deref(), Some("taotoken/ds"));
        assert!(!tui
            .client
            .accept_model_selection("gone", 2, Some("atomgit/ds".into())));
    }

    /// A lead selection must never label a member's same-named model.
    #[test]
    fn a_model_chosen_on_a_member_tab_is_the_leads() {
        let (host, tui, _woken) = screen_with(Arc::new(TwoAccounts));
        tui.client.follow("lead");
        described(&tui, "lead", "deepseek-flash");
        tui.client.look_at("lead~dev");
        described(&tui, "lead~dev", "deepseek-flash");

        tui.client.chose_model(Some("taotoken/ds".into()));

        assert_eq!(tui.client.selection(), None, "not the member's");
        assert_eq!(
            live(&tui, &host),
            None,
            "the member's wire name is ambiguous"
        );
        tui.client.look_at("lead");
        assert_eq!(tui.client.selection().as_deref(), Some("taotoken/ds"));
        assert_eq!(live(&tui, &host).as_deref(), Some("taotoken/ds"));
    }

    /// Switching between two accounts that send the same name, the description
    /// the switch causes can be folded before `/model` hears back and notes the
    /// new id — and then the list is marked from the old id, which the wire
    /// name still matches. Noting a new id asks for the list to be marked again
    /// (the loop does it on the answer's `Wake::Fact`); noting the same id does
    /// not.
    #[test]
    fn a_description_that_beat_the_reply_is_marked_again() {
        let (host, tui, _woken) = screen_with(Arc::new(TwoAccounts));
        tui.client.follow("lead");
        described(&tui, "lead", "deepseek-flash");
        tui.client.chose_model(Some("atomgit/ds".into()));
        assert!(tui.client.take_remark());
        assert_eq!(live(&tui, &host).as_deref(), Some("atomgit/ds"));

        // `/model taotoken/ds`: the description lands first, byte-identical.
        described(&tui, "lead", "deepseek-flash");
        assert_eq!(live(&tui, &host).as_deref(), Some("atomgit/ds"), "the race");
        // Then the reply, and the answer's wake.
        tui.client.chose_model(Some("taotoken/ds".into()));
        assert!(
            tui.client.take_remark(),
            "a moved id asks to be marked again"
        );
        assert!(!tui.client.take_remark(), "once");
        assert_eq!(live(&tui, &host).as_deref(), Some("taotoken/ds"));

        tui.client.chose_model(Some("taotoken/ds".into()));
        assert!(!tui.client.take_remark(), "the same id moved nothing");
    }

    /// The id is a note of the last `/model` this screen sent. When the agent
    /// has since moved to something that row does not send — switched from the
    /// web page, or by `/login` — the agent's own word wins.
    #[test]
    fn a_chosen_id_the_agent_has_moved_off_is_dropped() {
        let (host, tui, _woken) = screen_with(Arc::new(TwoAccounts));
        tui.client.follow("lead");
        described(&tui, "lead", "deepseek-flash");
        tui.client.chose_model(Some("taotoken/ds".into()));
        assert_eq!(live(&tui, &host).as_deref(), Some("taotoken/ds"));

        described(&tui, "lead", "glm5.3-flash-pro");
        assert_eq!(live(&tui, &host).as_deref(), Some("atomgit/glm"));
    }
}

#[cfg(test)]
mod bg_question_tests {
    use super::{as_background_question, became_ready, bg_answer_failure};
    use crate::ask::Asked;
    use crate::i18n::{t, Msg};
    use atomcode_harness::seams::Question;

    fn question(asker: Option<&str>) -> Asked {
        Question {
            prompt: "write it?".into(),
            options: Vec::new(),
            asker: asker.map(str::to_string),
            about: None,
        }
        .into()
    }

    /// 前台那条问询不论怎么答掉(这里走鼠标那条路:`take_id(..).finish(..)`),能接
    /// 后台问询的那一刻就轮到后台 —— 且只有那一刻,下一帧不再轮一次;输入框里有字
    /// 时不算能接,字清掉的那一刻才算。
    #[test]
    fn the_moment_the_screen_can_take_one_is_seen_once() {
        let h = crate::host::Host::new(
            std::sync::Arc::new(crate::module::Modules::new()),
            crate::host::default_layout(),
        );
        let fired = std::cell::Cell::new(0);
        let mut was = h.bg_question_ready();
        let mut frame = || {
            let is = h.bg_question_ready();
            if became_ready(was, is) {
                fired.set(fired.get() + 1);
            }
            was = is;
        };
        frame();
        let (id, _answer) = h.asks.push_with_id(question(None));
        frame();
        frame();
        h.asks.take_id(id).expect("front").finish(vec![None]);
        frame();
        frame();
        assert_eq!(fired.get(), 1);
        // 收回也是空出来。
        let (id, _answer) = h.asks.push_with_id(question(None));
        frame();
        assert!(h.asks.withdraw(id));
        frame();
        frame();
        assert_eq!(fired.get(), 2);
        // 人在打字:不算能接;发出去(输入框空了)的那一刻才算。
        h.moment.write().unwrap().input = "half a thought".into();
        frame();
        frame();
        assert_eq!(fired.get(), 2);
        h.moment.write().unwrap().input.clear();
        frame();
        frame();
        assert_eq!(fired.get(), 3);
        // 后台面板开着:键盘在面板手里,不算能接;收起的那一刻才算。
        h.moment.write().unwrap().bg_panel = Some(crate::bg::Panel::new(None));
        frame();
        frame();
        assert_eq!(fired.get(), 3);
        assert!(h.close_bg());
        frame();
        frame();
        assert_eq!(fired.get(), 4);
    }

    /// 前台答的那一下没送到,屏幕要明说(设计 §7):问题换了照宿主给的原因说,会话不在
    /// 后台了说它不在了,别的照宿主的拒绝说 —— 都不是空话。
    #[test]
    fn a_background_answer_that_did_not_land_is_said() {
        use atomcode_host_api::HostError;
        assert_eq!(
            bg_answer_failure(HostError::Busy {
                reason: "stale".into()
            }),
            "stale"
        );
        assert_eq!(
            bg_answer_failure(HostError::NotFound),
            t(Msg::BgAnswerGone).into_owned()
        );
        assert_eq!(
            bg_answer_failure(HostError::Failed {
                message: "gone".into()
            }),
            "gone"
        );
    }

    #[test]
    fn became_ready_is_an_edge_not_a_level() {
        assert!(became_ready(false, true));
        assert!(!became_ready(true, true));
        assert!(!became_ready(false, false));
        assert!(!became_ready(true, false));
    }

    /// 说清是哪个后台会话在问,记在它自己的位置上;原来的问者(那个会话的成员)不动。
    #[test]
    fn a_background_question_says_who_is_asking() {
        let who = "background [1] x is asking".to_string();
        let plain = as_background_question(question(None), who.clone());
        assert_eq!(plain.from_background.as_deref(), Some(who.as_str()));
        assert_eq!(plain.question.asker, None);
        let member = as_background_question(question(Some("scout")), who.clone());
        assert_eq!(member.from_background.as_deref(), Some(who.as_str()));
        assert_eq!(member.question.asker.as_deref(), Some("scout"));
    }
}

#[cfg(test)]
mod link_click_tests {
    use super::*;
    use crate::surface::Headless;

    /// What a click handed to the desktop, instead of a browser.
    #[derive(Default)]
    struct Recorded(Mutex<Vec<String>>);

    #[async_trait]
    impl atomcode_capabilities::tools::Opener for Recorded {
        fn describe(&self) -> String {
            "recorded".into()
        }
        async fn open(
            &self,
            target: &atomcode_capabilities::tools::OpenTarget,
        ) -> Result<String, String> {
            if let atomcode_capabilities::tools::OpenTarget::Url(url) = target {
                self.0.lock().unwrap().push(url.clone());
            }
            Ok(String::new())
        }
    }

    /// An opener that declines, the way the desktop one does over SSH.
    struct Declines;

    #[async_trait]
    impl atomcode_capabilities::tools::Opener for Declines {
        fn describe(&self) -> String {
            "declines".into()
        }
        async fn open(
            &self,
            _target: &atomcode_capabilities::tools::OpenTarget,
        ) -> Result<String, String> {
            Err("no display (SSH session)".into())
        }
    }

    const SIZE: (u16, u16) = (60, 24);

    fn screen_saying(text: &str) -> (Arc<Host>, Tui, Arc<Recorded>) {
        let (host, mut tui) = assemble(Headless::new(SIZE.0, SIZE.1));
        let recorded = Arc::new(Recorded::default());
        tui.opener = recorded.clone();
        {
            let mut stream = host.stream.write().expect("stream poisoned");
            let mut w = stream.writer("commands");
            w.emit(
                crate::block::Coord::default(),
                // What the model said: the reply a link like this arrives in.
                Arc::new(crate::content::ModelSaid(text.to_string())),
            );
        }
        (host, tui, recorded)
    }

    #[test]
    fn clicking_the_pinned_prompt_jumps_to_its_first_transcript_row() {
        let (host, tui) = assemble(Headless::new(SIZE.0, SIZE.1));
        host.set_history_layout_rows(Some(10));
        {
            let mut stream = host.stream.write().unwrap();
            let mut writer = stream.writer("commands");
            for (title, body) in [
                ("First question", "Details of the first question"),
                ("Second question", "Details of the second question"),
            ] {
                writer.emit(
                    crate::block::Coord::default(),
                    Arc::new(crate::content::UserSaid(format!("{title}\n{body}"))),
                );
                writer.emit(
                    crate::block::Coord::default(),
                    Arc::new(crate::content::ModelSaid(
                        (0..60).map(|n| format!("answer {n}\n")).collect(),
                    )),
                );
            }
        }
        for (title, body) in [
            ("Second question", "Details of the second question"),
            ("First question", "Details of the first question"),
        ] {
            let before = host.compose(SIZE);
            let header = before.part("stream.prompt").expect("the pinned prompt");
            assert!(header.lines[0].plain().contains(title));

            tui.act(
                Action::ClickAt(header.rect.x + 2, header.rect.y),
                &tui.client,
            );

            let after = host.compose(SIZE);
            assert!(after.part("stream.prompt").is_none());
            let stream = &after.part("stream").unwrap().lines;
            assert!(stream[0].plain().contains(title));
            assert!(stream[1].plain().contains(body));
            assert!(host
                .prompt_header_at(header.rect.x + 2, header.rect.y)
                .is_none());

            // A page up from the second prompt shows the end of the first answer.
            tui.act(Action::Scroll(-12), &tui.client);
        }
    }

    #[test]
    fn clicking_the_live_thinking_status_toggles_streamed_reasoning() {
        use crate::module::Mounted;
        use crate::modules::{live, transcript};
        use atomcode_harness::session::SessionEvent;

        let (host, tui) = assemble(Headless::new(SIZE.0, SIZE.1));
        host.modules
            .add_view(Arc::new(Mounted::<live::Live>::new()))
            .unwrap();
        host.modules
            .add_producer(transcript::Transcript::new())
            .unwrap();
        host.moment.write().unwrap().activity = crate::moment::Activity::Working;
        host.absorb(&SessionEvent::TurnStart { turn: 1 });
        host.absorb(&SessionEvent::AssistantChunk {
            turn: 1,
            round: 1,
            delta: "received thought".into(),
            reasoning: true,
        });

        let click_status = |message| {
            let frame = host.compose(SIZE);
            let live = frame.part(live::ID).unwrap();
            let row = live
                .lines
                .iter()
                .position(|line| line.plain().contains(t(message).as_ref()))
                .unwrap();
            let text = live.lines[row].plain();
            let (before, _) = text.split_once("Ctrl+O").unwrap();
            let x = live.rect.x + crate::width::str_width(before) as u16;
            let y = live.rect.y + row as u16;
            assert!(!host.reasoning_toggle_at(live.rect.right() - 1, y));
            assert!(host.reasoning_toggle_at(x, y));
            tui.act(Action::ClickAt(x, y), &tui.client);
        };
        let thought_is_visible = || {
            host.compose(SIZE)
                .rows()
                .iter()
                .any(|row| row.contains("received thought"))
        };
        assert!(!thought_is_visible());
        click_status(Msg::LiveThinkingReceiving);
        assert!(thought_is_visible());
        click_status(Msg::LiveThinkingExpanded);
        assert!(!thought_is_visible());

        let narrow = host.compose((15, SIZE.1));
        let live = narrow.part(live::ID).unwrap();
        assert!(
            (live.rect.y..live.rect.bottom()).all(|y| !host.reasoning_toggle_at(live.rect.x, y))
        );
    }

    /// Every cell the painted frame draws `url` on, top to bottom.
    fn cells_of(host: &Host, url: &str) -> Vec<(u16, u16)> {
        let frame = host.compose(SIZE);
        (0..SIZE.1)
            .flat_map(|y| (0..SIZE.0).map(move |x| (x, y)))
            .filter(|&(x, y)| frame.link_at(x, y).as_deref() == Some(url))
            .collect()
    }

    /// What was opened once the double-click window is over — on the paused
    /// clock these tests run on, so the wait costs nothing.
    async fn opened(recorded: &Recorded) -> Vec<String> {
        tokio::time::sleep(MULTI_CLICK * 2).await;
        recorded.0.lock().unwrap().clone()
    }

    fn tip(host: &Host) -> Option<(String, bool)> {
        let m = host.moment.read().unwrap();
        m.notice.as_ref().map(|n| (n.text.clone(), n.refused))
    }

    /// **The case this exists for.** The screen captures the mouse, so a click
    /// on a link never reached the terminal that OSC 8 left it to — a link
    /// drawn as a link that nothing opened. The click now opens it, from
    /// either row of an address too long for one, and says so on the tip row.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_click_on_a_link_opens_the_whole_address() {
        let url = "https://gitcode.com/atomgit_atomcode/atomcode/merge_requests/new?source_branch=release/v5.2.0";
        for pick_last_row in [false, true] {
            let (host, tui, recorded) = screen_saying(&format!("如需建 MR：{url}"));
            let cells = cells_of(&host, url);
            let rows: std::collections::BTreeSet<u16> = cells.iter().map(|c| c.1).collect();
            assert!(rows.len() > 1, "at 60 columns the address wraps: {cells:?}");
            let (x, y) = match pick_last_row {
                false => cells[0],
                true => *cells.last().unwrap(),
            };
            tui.act(Action::ClickAt(x, y), &tui.client);
            assert_eq!(opened(&recorded).await, vec![url.to_string()]);
            let (tip, refused) = tip(&host).unwrap_or_default();
            assert!(
                tip.contains(url),
                "the tip row says what is opening: {tip:?}"
            );
            assert!(!refused);
        }
    }

    /// An issue on `/changelog`'s Issues tab is a title with no address on
    /// screen — and a click on the title opens the issue, the same as a link in
    /// a reply. The sheet is a panel, not the stream, so this is the panel's
    /// cells being read off the same painted frame.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_click_on_an_issue_title_in_the_sheet_opens_it() {
        let url = "https://atomgit.com/atomgit_atomcode/atomcode/issues/1182";
        let (host, tui, recorded) = screen_saying("hi");
        let mut doc = crate::sheet::Doc::new(
            "changelog",
            Vec::new(),
            vec![
                crate::sheet::DocTab::new("概览", "- **一点**"),
                crate::sheet::DocTab::new(
                    "Issues (1)",
                    format!("- [#1182 Windows 终端二维码显示异常]({url})"),
                ),
            ],
        );
        doc.show(1);
        host.modules
            .add_view(Arc::new(crate::module::Mounted::<
                crate::modules::sheet::SheetView,
            >::new()))
            .expect("the sheet mounts");
        assert!(host.open_sheet(crate::sheet::Sheet::doc(doc)));
        let cells = cells_of(&host, url);
        assert!(!cells.is_empty(), "the title is drawn as the link");
        tui.act(Action::ClickAt(cells[0].0, cells[0].1), &tui.client);
        assert_eq!(opened(&recorded).await, vec![url.to_string()]);
    }

    /// A second press inside the double-click window is a double-click —
    /// selecting the address to copy it — and the first click stands down
    /// rather than also opening a browser.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_double_click_on_a_link_selects_it_and_opens_nothing() {
        let url = "https://example.com/x";
        let (host, tui, recorded) = screen_saying(&format!("见 {url}"));
        let (x, y) = cells_of(&host, url)[0];
        tui.act(Action::ClickAt(x, y), &tui.client);
        // The second press, as the pointer loop counts it.
        tui.presses.fetch_add(1, Ordering::SeqCst);
        assert!(opened(&recorded).await.is_empty());
        assert_eq!(tip(&host), None, "and says nothing about opening");
    }

    /// Over SSH or with no display the opener declines, and the tip row says
    /// why rather than leaving "opening…" up over nothing.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_link_that_cannot_be_opened_says_why() {
        let url = "https://example.com/x";
        let (host, mut tui, _) = screen_saying(&format!("见 {url}"));
        tui.opener = Arc::new(Declines);
        let (x, y) = cells_of(&host, url)[0];
        tui.act(Action::ClickAt(x, y), &tui.client);
        tokio::time::sleep(MULTI_CLICK * 2).await;
        let (tip, refused) = tip(&host).expect("something is said");
        assert!(tip.contains("SSH"), "{tip:?}");
        assert!(refused);
    }

    /// A click beside the link opens nothing.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_click_beside_a_link_opens_nothing() {
        let url = "https://example.com/x";
        let (host, tui, recorded) = screen_saying(&format!("见 {url}"));
        let (x, y) = cells_of(&host, url)[0];
        tui.act(Action::ClickAt(x.saturating_sub(3), y), &tui.client);
        assert!(opened(&recorded).await.is_empty());
    }

    /// Only a web address opens on a click. A `file://` link to a script would
    /// run it — one click, no question asked, on text the model wrote.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_click_on_a_file_link_opens_nothing() {
        let url = "file:///tmp/run-me.command";
        let (host, tui, recorded) = screen_saying(&format!("see {url}"));
        let cells = cells_of(&host, url);
        assert!(!cells.is_empty(), "it is drawn as a link all the same");
        tui.act(Action::ClickAt(cells[0].0, cells[0].1), &tui.client);
        assert!(opened(&recorded).await.is_empty());
    }

    #[test]
    fn only_a_web_address_with_a_host_is_opened() {
        assert_eq!(
            link_to_open("https://a.example/b").as_deref(),
            Some("https://a.example/b")
        );
        assert!(link_to_open("HTTP://a.example").is_some());
        assert_eq!(link_to_open("https://"), None);
        assert_eq!(link_to_open("file:///Applications/Calculator.app"), None);
        assert_eq!(link_to_open("vscode://file/x"), None);
        assert_eq!(link_to_open("javascript:alert(1)"), None);
        assert_eq!(link_to_open("https://a.example/\u{1b}]52;c;x"), None);
    }
}

#[cfg(test)]
mod opening_line_tests {
    use super::opens_a_turn_on_screen;
    use atomcode_kernel::session::{InjectionOrigin, SessionEvent};

    fn injected(origin: InjectionOrigin) -> SessionEvent {
        SessionEvent::Injected {
            turn: 3,
            text: "后台「审查」的结果回来了".into(),
            origin,
        }
    }

    /// A report coming home opens the lead's turn on screen, as a person's
    /// message does — so the working line comes up under it rather than
    /// waiting out however long the model thinks before its first word.
    #[test]
    fn a_report_coming_home_opens_the_turn_on_screen() {
        let nobody = |_: u64| false;
        let from_background = injected(InjectionOrigin::Peer {
            from: "bg-1".into(),
            outside: true,
            source_turn: None,
        });
        let from_a_member = injected(InjectionOrigin::Peer {
            from: "lead/scout".into(),
            outside: false,
            source_turn: None,
        });
        let typed = SessionEvent::UserMessage {
            turn: 3,
            text: "hi".into(),
            images: vec![],
        };
        assert!(opens_a_turn_on_screen(&from_background, nobody));
        assert!(opens_a_turn_on_screen(&from_a_member, nobody));
        assert!(opens_a_turn_on_screen(&typed, nobody));
    }

    /// A report kept from a stopped turn is written ahead of the person's next
    /// message: when that message is on its way into the same turn, the
    /// message opens it, not the report.
    #[test]
    fn a_report_ahead_of_a_person_s_message_does_not_open_the_turn() {
        let report = injected(InjectionOrigin::Peer {
            from: "lead/scout".into(),
            outside: false,
            source_turn: None,
        });
        assert!(!opens_a_turn_on_screen(&report, |turn| turn == 3));
        assert!(
            opens_a_turn_on_screen(&report, |turn| turn == 2),
            "a message taken by an earlier turn says nothing about this one"
        );
    }

    /// What the runtime slips in on its own is not a line a turn opens with:
    /// a reminder written ahead of the person's message must not raise the
    /// working line above that message.
    #[test]
    fn what_the_runtime_slips_in_does_not() {
        let nobody = |_: u64| false;
        assert!(!opens_a_turn_on_screen(
            &injected(InjectionOrigin::Reminder),
            nobody
        ));
        assert!(!opens_a_turn_on_screen(
            &injected(InjectionOrigin::Memory),
            nobody
        ));
        let step = SessionEvent::StepStart { turn: 3, step: 1 };
        assert!(!opens_a_turn_on_screen(&step, nobody));
    }
}

#[cfg(test)]
mod recap_tests {
    use super::{reply_rows, wants_recap, RECAP_AFTER};
    use std::time::Duration;

    /// Only a turn a person comes back to gets one: looked away, ran long, or
    /// said more than a screen holds. A short answer someone watched does not.
    #[test]
    fn a_recap_is_for_a_turn_a_person_comes_back_to() {
        let short = Some(Duration::from_secs(5));
        assert!(!wants_recap(short, false, 10, 24), "short, watched, fits");
        assert!(wants_recap(short, true, 10, 24), "looked away");
        assert!(wants_recap(Some(RECAP_AFTER), false, 10, 24), "ran long");
        assert!(wants_recap(short, false, 25, 24), "past a screenful");
        assert!(!wants_recap(None, false, 0, 24), "nothing known: none");
    }

    #[test]
    fn rows_count_wrapping_at_the_width() {
        assert_eq!(reply_rows("", 80), 0);
        assert_eq!(reply_rows("a\nb", 80), 2);
        assert_eq!(reply_rows(&"x".repeat(156), 80), 2, "78 cells a row");
        assert_eq!(reply_rows("\n", 80), 1, "a blank line is a row");
    }
}

#[cfg(test)]
mod midturn_command_tests {
    use super::*;
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};

    fn screen() -> (Arc<Host>, Tui, mpsc::UnboundedReceiver<Wake>) {
        let (host, tui) = assemble(Headless::new(100, 24));
        let (wake, woken) = mpsc::unbounded_channel();
        *tui.wake.lock().expect("wake poisoned") = Some(wake);
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().expect("ctx poisoned") = Some(app.context());
        (host, tui, woken)
    }

    /// The kinds the conversation holds, in order.
    fn kinds(host: &Arc<Host>) -> Vec<&'static str> {
        let stream = host.stream.read().expect("stream poisoned");
        stream.slots().iter().map(|s| s.block().kind()).collect()
    }

    async fn answered(woken: &mut mpsc::UnboundedReceiver<Wake>) {
        let woke = tokio::time::timeout(std::time::Duration::from_secs(5), woken.recv()).await;
        assert!(matches!(woke, Ok(Some(Wake::Fact))), "the command answered");
    }

    struct Agrees;
    #[async_trait]
    impl HostControl for Agrees {
        async fn call(&self, _: HostCommand) -> Result<HostReply, atomcode_host_api::HostError> {
            Ok(HostReply::Done)
        }
        fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
            mpsc::unbounded_channel().1
        }
    }

    /// Shift+Tab says nothing while the status row shows the mode, and says the
    /// new mode once a person has taken it off the row.
    #[tokio::test]
    async fn shift_tab_says_the_mode_when_the_row_does_not_show_it() {
        let (host, tui, mut woken) = screen();
        let (tx, _rx) = mpsc::unbounded_channel();
        tui.client.connect(tx, Arc::new(Agrees));
        let _ = host
            .commands
            .add(Arc::new(crate::commands::SessionCommands));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        let _ = app.context().provide::<AgentClientSvc>(tui.client.clone());
        *tui.ctx.lock().expect("ctx poisoned") = Some(app.context());
        host.moment.write().unwrap().mode = Some(atomcode_host_api::Mode::Ask);

        let before = kinds(&host).len();
        tui.cycle_mode();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), woken.recv()).await;
        assert_eq!(&kinds(&host)[before..], &[] as &[&str], "the row shows it");

        let (footer, problems) = crate::footer::Footer::read("model, cwd", "");
        assert!(problems.is_empty());
        host.moment.write().unwrap().footer = footer;
        tui.cycle_mode();
        answered(&mut woken).await;
        assert_eq!(&kinds(&host)[before..], &["command"]);
    }

    #[test]
    fn failed_runtime_terminal_is_red_without_a_committed_fact() {
        use crate::text::Light;
        use atomcode_kernel::event::StopReason;
        let (host, tui, _) = screen();
        assert!(tui.on_event(AgentEvent::TurnComplete {
            provider_failure: None,
            turn: Some(1),
            reason: StopReason::ProviderError,
        }));
        assert_eq!(host.light(), Some(Light::Failed));
        assert!(tui.on_event(AgentEvent::TurnComplete {
            provider_failure: None,
            turn: Some(2),
            reason: StopReason::Stopped,
        }));
        assert_eq!(host.light(), Some(Light::Idle));
        host.moment.write().unwrap().last_turn_stop = Some(StopReason::Timeout);
        tui.on_event(AgentEvent::TurnStarted { turn: Some(3) });
        assert_eq!(host.light(), Some(Light::Busy));
    }

    #[test]
    fn memory_reply_opens_a_scrollable_document_with_the_complete_workflow() {
        let (host, tui, _) = screen();
        host.modules
            .add_view(Arc::new(crate::module::Mounted::<
                crate::modules::sheet::SheetView,
            >::new()))
            .unwrap();
        let session = tui.client.session();
        tui.client
            .view
            .lock()
            .unwrap()
            .memory_invocations
            .insert("memory".into(), session);
        let workflow = format!(
            "# Project\n{}\nLAST-WORKFLOW-STEP",
            "- step\n".repeat(1_000)
        );
        tui.on_event(AgentEvent::Invoked {
            id: "memory".into(),
            output: serde_json::json!([
                {"scope":"project", "path":"/project/memory.md", "text":workflow},
                {"scope":"global", "path":"/global/memory.md", "text":"GLOBAL MEMORY"},
                {"scope":"local", "path":"/local/memory.md", "text":""}
            ])
            .to_string(),
            queued: false,
            failed: Some(false),
        });
        let moment = host.moment.read().unwrap();
        let crate::sheet::Page::Doc(doc) = &moment.sheet.as_ref().unwrap().page else {
            panic!("memory document");
        };
        assert_eq!(doc.tabs.len(), 3);
        assert!(doc.tabs[0].markdown.contains(&workflow));
        assert!(doc.tabs[1].markdown.contains("GLOBAL MEMORY"));
        assert!(!doc.tabs[0].markdown.contains("GLOBAL MEMORY"));
        assert!(doc
            .lines(40)
            .iter()
            .any(|line| line.plain().contains("LAST-WORKFLOW-STEP")));
    }

    #[test]
    fn a_late_memory_reply_does_not_enter_the_replacement_session() {
        let (host, tui, _) = screen();
        tui.client
            .view
            .lock()
            .unwrap()
            .memory_invocations
            .insert("old-memory".into(), "a-session-no-longer-on-screen".into());
        let before = kinds(&host);
        assert!(!tui.on_event(AgentEvent::Invoked {
            id: "old-memory".into(),
            output: "old project's memory".into(),
            queued: false,
            failed: Some(false),
        }));
        assert_eq!(kinds(&host), before);
        assert!(host.moment.read().unwrap().sheet.is_none());
    }

    #[test]
    fn goal_start_acknowledgement_does_not_precede_the_user_message_in_transcript() {
        for locale in [crate::i18n::Locale::En, crate::i18n::Locale::ZhCn] {
            let (host, tui, _) = screen();
            let before = kinds(&host);
            let output =
                crate::i18n::product::t_with(locale, crate::i18n::product::Msg::GoalStarted)
                    .into_owned();
            assert!(tui.on_event(AgentEvent::Invoked {
                id: "goal-start".into(),
                output: output.clone(),
                queued: false,
                failed: Some(false)
            }));
            assert_eq!(kinds(&host), before);
            assert_eq!(
                host.moment.read().unwrap().notice.as_ref().unwrap().text,
                output
            );
        }
    }

    #[test]
    fn tool_progress_replaces_only_the_pending_card_and_never_becomes_history() {
        use crate::block::{Content, RenderCtx};
        let (host, tui, _) = screen();
        host.modules
            .add_producer(crate::modules::transcript::Transcript::new())
            .unwrap();
        let facts = crate::conformance::facts();
        for fact in &facts {
            if matches!(
                fact,
                atomcode_harness::session::SessionEvent::ToolResultLogged { .. }
            ) {
                break;
            }
            host.absorb(fact);
        }
        let before = kinds(&host);
        for seconds in [1, 2] {
            assert!(tui.on_event(AgentEvent::ToolProgress {
                call_id: "c1".into(),
                message: format!("Searching · {seconds}s elapsed · linked"),
            }));
        }
        let read = |call: &str| {
            let stream = host.stream.read().unwrap();
            let block = stream
                .slots()
                .iter()
                .find_map(|slot| {
                    slot.block()
                        .content
                        .as_tool_call()
                        .filter(|tool| tool.call_id == call)
                })
                .unwrap();
            let ctx = RenderCtx::bare(120);
            (
                block.progress.clone(),
                block
                    .summary_lines(&ctx)
                    .iter()
                    .map(|line| line.plain())
                    .collect::<Vec<_>>()
                    .join("\n"),
                block.content_hash(),
            )
        };
        assert_eq!(kinds(&host), before);
        assert!(read("c1").1.contains("2s elapsed"));
        assert!(!read("c1").1.contains("1s elapsed"));
        assert_eq!(read("c2").0, None);
        let moment = host.moment.read().unwrap().clone();
        let drawn = host
            .transcript_lines(120, &moment)
            .iter()
            .map(|line| line.plain())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            drawn.contains("2s elapsed"),
            "parallel calls must not hide progress behind their group: {drawn}"
        );
        assert!(moment.notice.is_none());
        let result = facts.iter().find(|fact| matches!(fact, atomcode_harness::session::SessionEvent::ToolResultLogged { call_id, .. } if call_id == "c1")).unwrap();
        host.absorb(result);
        let finished = read("c1");
        assert_eq!(finished.0, None);
        assert!(!tui.on_event(AgentEvent::ToolProgress {
            call_id: "c1".into(),
            message: "late activity".into()
        }));
        assert_eq!(read("c1"), finished);
        host.switch_view();
        assert!(!tui.on_event(AgentEvent::ToolProgress {
            call_id: "c2".into(),
            message: "old session".into()
        }));
        // A terminal without individual tool results must also remove activity.
        for fact in &facts {
            if matches!(
                fact,
                atomcode_harness::session::SessionEvent::ToolResultLogged { .. }
            ) {
                break;
            }
            host.absorb(fact);
        }
        assert!(host.tool_progress("c1", "Searching before interruption"));
        let terminal = facts
            .iter()
            .find(|fact| {
                matches!(
                    fact,
                    atomcode_harness::session::SessionEvent::TurnEnd { .. }
                )
            })
            .unwrap();
        host.absorb(terminal);
        assert_eq!(read("c1").0, None);
        assert!(!host.tool_progress("c1", "late interrupted activity"));
    }

    #[test]
    fn orphan_tool_progress_does_not_become_a_global_notice() {
        let (host, tui, _) = screen();
        let before = kinds(&host);
        assert!(!tui.on_event(AgentEvent::ToolProgress {
            call_id: "search-1".into(),
            message: "Searching · 2s elapsed · linked".into()
        }));
        assert_eq!(kinds(&host), before);
        assert!(host.moment.read().unwrap().notice.is_none());
    }

    #[test]
    fn stream_continuation_progress_is_visible_on_the_tip_row() {
        let (host, tui, _) = screen();
        assert!(tui.on_event(AgentEvent::StreamRecovery {
            attempt: 1,
            max_attempts: 1,
            recovered: false,
        }));
        assert!(host
            .moment
            .read()
            .unwrap()
            .notice
            .as_ref()
            .unwrap()
            .text
            .contains("1/1"));
    }

    #[test]
    fn a_refused_queued_send_returns_its_own_text_and_keeps_other_sends() {
        let (host, tui, _) = screen();
        host.add_steering("first", "first message");
        host.add_steering("second", "second message");
        host.moment.write().unwrap().last_sent = Some(std::sync::Arc::new("second message".into()));
        tui.on_event(AgentEvent::Rejected {
            command: "first".into(),
            error: atomcode_kernel::event::CommandError::Busy {
                reason: "closing".into(),
            },
        });
        let moment = host.moment.read().unwrap();
        assert_eq!(moment.input, "first message");
        assert_eq!(moment.steering, "second message");
        assert_eq!(moment.queued.len(), 1);
        assert_eq!(moment.queued[0].id, "second");
        drop(moment);
        // A newer draft must never be overwritten by another refusal.
        host.moment.write().unwrap().input = "new draft".into();
        tui.on_event(AgentEvent::Rejected {
            command: "second".into(),
            error: atomcode_kernel::event::CommandError::Busy {
                reason: "closing".into(),
            },
        });
        let moment = host.moment.read().unwrap();
        assert_eq!(moment.input, "new draft");
        assert!(moment.queued.is_empty());
        assert!(moment.steering.is_empty());
    }

    #[test]
    fn asynchronous_turn_command_success_does_not_race_the_transcript() {
        for line in ["/init", "/worklog yesterday", "/review patch"] {
            for queued in [true, false] {
                let (host, tui, _) = screen();
                tui.client
                    .view
                    .lock()
                    .unwrap()
                    .turn_invocations
                    .insert("invoke".into(), line.into());
                let before = kinds(&host);
                tui.on_event(AgentEvent::Invoked {
                    id: "invoke".into(),
                    output: "starting".into(),
                    queued,
                    failed: Some(false),
                });
                assert_eq!(kinds(&host), before, "{line}, queued={queued}");
            }
        }
    }

    #[test]
    fn asynchronous_turn_command_failure_keeps_the_invocation_and_error() {
        let (host, tui, _) = screen();
        tui.client
            .view
            .lock()
            .unwrap()
            .turn_invocations
            .insert("invoke".into(), "/worklog invalid".into());
        let before = kinds(&host).len();
        tui.on_event(AgentEvent::Invoked {
            id: "invoke".into(),
            output: "invalid date".into(),
            queued: true,
            failed: Some(true),
        });
        assert_eq!(&kinds(&host)[before..], &["user", "command"]);
        let stream = host.stream.read().unwrap();
        let shown = stream
            .slots()
            .last()
            .unwrap()
            .block()
            .content
            .lines(&crate::block::RenderCtx::bare(100));
        assert!(shown
            .iter()
            .any(|line| line.plain().contains("invalid date")));
    }

    #[test]
    fn an_older_receipt_cannot_silently_hide_a_command_error() {
        let (host, tui, _) = screen();
        tui.client
            .view
            .lock()
            .unwrap()
            .turn_invocations
            .insert("invoke".into(), "/worklog invalid".into());
        let before = kinds(&host).len();
        tui.on_event(AgentEvent::Invoked {
            id: "invoke".into(),
            output: "invalid date".into(),
            queued: false,
            failed: None,
        });
        assert_eq!(&kinds(&host)[before..], &["user", "command"]);
    }

    /// `/status` typed while a reply was still arriving had its echo put in at
    /// once and its answer seconds later, with the reply's paragraphs between
    /// them. While a turn runs the line goes in with its answer, the two
    /// together at the end.
    #[tokio::test]
    async fn a_command_typed_mid_turn_lands_with_its_answer() {
        let (host, tui, mut woken) = screen();
        host.moment.write().expect("moment poisoned").turn_open = true;
        let before = kinds(&host).len();
        tui.run_typed_command("/no-such-command");
        assert_eq!(
            host.moment
                .read()
                .unwrap()
                .history
                .last()
                .map(String::as_str),
            Some("/no-such-command")
        );
        assert_eq!(
            kinds(&host).len(),
            before,
            "nothing in the conversation before the answer: {:?}",
            kinds(&host)
        );
        answered(&mut woken).await;
        let after = kinds(&host);
        assert_eq!(
            &after[before..],
            &["user", "command"],
            "the line, then what it said, side by side"
        );
    }

    /// Between turns nothing else writes: the line is echoed at once, so a slow
    /// command shows it was taken.
    #[tokio::test]
    async fn a_command_typed_between_turns_is_echoed_at_once() {
        let (host, tui, mut woken) = screen();
        let before = kinds(&host).len();
        tui.run_typed_command("/no-such-command");
        assert_eq!(
            host.moment
                .read()
                .unwrap()
                .history
                .last()
                .map(String::as_str),
            Some("/no-such-command")
        );
        assert_eq!(&kinds(&host)[before..], &["user"]);
        answered(&mut woken).await;
        assert_eq!(&kinds(&host)[before..], &["user", "command"]);
    }

    #[test]
    fn only_a_new_goal_condition_opens_the_duplicate_turn() {
        assert!(starts_goal_turn("/goal 分析当前项目死代码"));
        assert!(starts_goal_turn("  /goal   ship it  "));
        for command in [
            "/goal",
            "/goal status",
            "/goal 状态",
            "/goal pause",
            "/goal stop",
            "/goal help",
            "/goal questions",
            "/goal answer 900 B",
            "/goal answer\t900 B",
            "/goal report",
            "/goal recheck",
            "/loop ship it",
        ] {
            assert!(!starts_goal_turn(command), "misclassified {command:?}");
        }
    }

    /// Holding the echo must not make a failed goal command disappear. There
    /// is no goal capability in this deliberately empty command tree, so the
    /// refused answer must put both the command and its reason down together.
    #[tokio::test]
    async fn a_goal_that_did_not_start_keeps_its_command_echo() {
        let (host, tui, mut woken) = screen();
        let before = kinds(&host).len();
        tui.run_typed_command("/goal ship it");
        assert_eq!(kinds(&host).len(), before, "echo waits for the answer");
        answered(&mut woken).await;
        assert_eq!(&kinds(&host)[before..], &["user", "command"]);
    }

    #[test]
    fn opening_a_background_panel_requests_a_foreground_switch() {
        let (_, tui, mut woken) = screen();
        let source = tui.client.root();
        tui.run_bg_step(crate::bg::Step::Open {
            id: "running-review".into(),
        });
        assert!(
            matches!(woken.try_recv(), Ok(Wake::Foreground { session, target, .. })
            if session == source && target == "running-review")
        );
        tui.run_bg_step(crate::bg::Step::Open {
            id: "running-review".into(),
        });
        assert!(
            woken.try_recv().is_err(),
            "duplicate clicks, resume and cancel are not queued"
        );
    }

    #[test]
    fn an_old_background_switch_refusal_cannot_clear_a_new_switch() {
        let (_, tui, _) = screen();
        tui.background_switching.store(2, Ordering::SeqCst);
        *tui.pending_background_switch.lock().unwrap() = Some(PendingBackgroundSwitch {
            target: "review".into(),
            return_to: "main".into(),
            label: "code-review".into(),
        });
        assert!(!tui.finish_background_switch(1, "review"));
        assert_eq!(tui.background_switching.load(Ordering::SeqCst), 2);
        assert!(tui.pending_background_switch.lock().unwrap().is_some());
        assert!(tui.finish_background_switch(2, "review"));
        assert_eq!(tui.background_switching.load(Ordering::SeqCst), 0);
        assert!(tui.pending_background_switch.lock().unwrap().is_none());
    }

    /// `main` on a background breadcrumb is not an in-runtime member switch:
    /// it asks the host to foreground the origin without cancelling the turn.
    #[test]
    fn main_on_a_background_team_strip_foregrounds_the_origin() {
        let (host, tui, mut woken) = screen();
        host.moment.write().expect("moment poisoned").team_return =
            Some(crate::moment::TeamReturn {
                session: "lead-1".into(),
                current_label: "code-review".into(),
            });

        tui.take_team_target("lead-1");

        assert!(matches!(
            woken.try_recv(),
            Ok(Wake::Foreground { target, .. }) if target == "lead-1"
        ));
    }
}

#[cfg(test)]
mod paste_habit_tests {
    use super::*;

    fn screen() -> (Arc<Host>, Tui) {
        let (host, tui) = assemble(Headless::new(60, 24));
        host.modules
            .add_view(Arc::new(crate::module::Mounted::<
                crate::modules::input::Input,
            >::new()))
            .unwrap();
        (host, tui)
    }

    #[test]
    fn password_focus_keeps_mouse_handoff_without_answering_or_changing_the_draft() {
        let (host, tui) = screen();
        tui.keys.add(&crate::keymap::Default_).unwrap();
        host.moment.write().unwrap().input = "keep draft".into();
        host.moment.write().unwrap().turn_open = true;
        let (reply, mut answered) = tokio::sync::oneshot::channel();
        host.ask_secret("SSH password:", reply);
        host.secret_paste("private");
        assert!(tui.surface.mouse());
        tui.run_secret_key(crate::surface::KeyPress::ctrl('g'), &tui.client);
        assert!(
            !tui.surface.mouse(),
            "Ctrl+G reaches the mouse even during askpass"
        );
        assert!(host.secret_waiting());
        assert_eq!(host.secrets.asking().unwrap().typed, 7);
        assert!(matches!(
            answered.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(typed(&host), "keep draft");
        assert!(host.moment.read().unwrap().turn_open);
        assert!(!host.moment.read().unwrap().stopping);
        tui.run_secret_key(crate::surface::KeyPress::ctrl('c'), &tui.client);
        assert_eq!(
            answered.try_recv().unwrap(),
            None,
            "Ctrl+C still refuses only the password"
        );
        assert_eq!(typed(&host), "keep draft");
    }

    #[test]
    fn password_paste_gestures_never_edit_the_composer_or_attach_images() {
        for gesture in [
            "middle",
            "menu",
            "ctrl-v",
            #[cfg(target_os = "macos")]
            "cmd-v",
        ] {
            let (host, tui) = screen();
            tui.keys.add(&crate::keymap::Default_).unwrap();
            host.moment.write().unwrap().input = "keep draft".into();
            let before = host.stream.read().unwrap().len();
            let (reply, mut answered) = tokio::sync::oneshot::channel();
            host.ask_secret("password:", reply);
            tui.surface.copy("private");
            match gesture {
                "middle" => {
                    tui.paste_clipboard_text(&tui.client);
                }
                "menu" => {
                    tui.run_menu_item("paste", &tui.client);
                }
                "cmd-v" => {
                    tui.run_secret_key(crate::keymap::parse_chord("cmd+v").unwrap(), &tui.client)
                }
                _ => tui.run_secret_key(crate::surface::KeyPress::ctrl('v'), &tui.client),
            }
            assert!(host.secret_waiting(), "{gesture}");
            assert_eq!(host.secrets.asking().unwrap().typed, 7, "{gesture}");
            assert_eq!(typed(&host), "keep draft", "{gesture}");
            assert!(host.moment.read().unwrap().attachments.is_empty());
            assert_eq!(host.stream.read().unwrap().len(), before);
            tui.run_secret_key(
                crate::surface::KeyPress::plain(crate::surface::Key::Enter),
                &tui.client,
            );
            assert_eq!(answered.try_recv().unwrap().as_deref(), Some("private"));
        }
    }

    #[test]
    fn password_copy_shortcut_copies_only_the_masked_screen_selection() {
        let (host, tui) = screen();
        tui.keys.add(&crate::keymap::Default_).unwrap();
        host.moment.write().unwrap().input = "keep draft".into();
        let (reply, mut answered) = tokio::sync::oneshot::channel();
        host.ask_secret("password:", reply);
        host.secret_paste("private");
        host.compose((60, 24));
        let field = host.field_rect().unwrap();
        let mut selection = crate::moment::Selection::at(field.x, field.y + 1);
        selection.head = (field.x + field.w - 1, field.y + 1);
        host.moment.write().unwrap().selection = Some(selection);
        tui.run_secret_key(
            crate::surface::KeyPress::new(
                crate::surface::Key::Char('c'),
                crate::surface::Mods {
                    cmd: true,
                    ..crate::surface::Mods::NONE
                },
            ),
            &tui.client,
        );
        let copied = tui.surface.clipboard_text().expect("selection was copied");
        assert!(copied.contains("password:"), "{copied:?}");
        assert!(!copied.contains("private"));
        assert!(!copied.contains("keep draft"));
        assert!(host.secret_waiting());
        assert!(matches!(
            answered.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(typed(&host), "keep draft");
    }

    #[test]
    fn password_ctrl_v_over_ssh_does_not_read_the_server_clipboard() {
        let (host, tui) = assemble(Arc::new(RemotePasteSurface));
        tui.keys.add(&crate::keymap::Default_).unwrap();
        let (reply, mut answered) = tokio::sync::oneshot::channel();
        host.ask_secret("password:", reply);
        tui.run_secret_key(crate::surface::KeyPress::ctrl('v'), &tui.client);
        assert!(host.secret_waiting());
        assert_eq!(host.secrets.asking().unwrap().typed, 0);
        host.secret_paste("client paste");
        tui.run_secret_key(
            crate::surface::KeyPress::plain(crate::surface::Key::Enter),
            &tui.client,
        );
        assert_eq!(
            answered.try_recv().unwrap().as_deref(),
            Some("client paste")
        );
        assert!(typed(&host).is_empty());
    }

    #[test]
    fn status_and_usage_open_their_tabs_without_toggling_the_panel_closed() {
        let (host, tui) = screen();
        for (action, tab) in [
            (Action::OpenStatus, crate::settings::Tab::Status),
            (Action::OpenStatus, crate::settings::Tab::Status),
            (Action::OpenUsage, crate::settings::Tab::Usage),
            (Action::OpenStatus, crate::settings::Tab::Status),
        ] {
            tui.act(action, &tui.client);
            let m = host.moment.read().unwrap();
            assert_eq!(m.settings_panel.as_ref().unwrap().tab, tab);
        }
    }

    #[test]
    fn the_theme_command_selects_the_theme_setting_in_the_existing_panel() {
        use crate::settings::{Applies, SettingKind, SettingRow, SettingsView, Step, Tab};
        let (host, tui) = screen();
        host.moment.write().unwrap().settings = SettingsView::new(vec![
            SettingRow {
                id: "ui.mouse".into(),
                label: "Mouse".into(),
                value: "true".into(),
                kind: SettingKind::Boolean,
                applies: Applies::Restart,
            },
            SettingRow {
                id: "ui.theme".into(),
                label: "Theme".into(),
                value: "dark".into(),
                kind: SettingKind::Choice(vec!["auto".into(), "dark".into(), "light".into()]),
                applies: Applies::Restart,
            },
        ]);
        tui.act(Action::OpenStatus, &tui.client);
        for _ in 0..2 {
            tui.act(Action::OpenSetting("ui.theme"), &tui.client);
            let moment = host.moment.read().unwrap();
            let panel = moment.settings_panel.as_ref().unwrap();
            assert_eq!(panel.tab, Tab::Config);
            assert_eq!(panel.query, "ui.theme");
            assert_eq!(panel.query_caret, panel.query.len());
            let rows = moment.settings.matching(&panel.query);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[panel.cursor].id, "ui.theme");
        }
        let (_, step) =
            host.settings_key(crate::surface::KeyPress::plain(crate::surface::Key::Enter));
        assert_eq!(
            step,
            Some(Step::Set {
                id: "ui.theme".into(),
                value: "light".into(),
            })
        );
    }

    fn typed(host: &Host) -> String {
        host.moment.read().expect("moment poisoned").input.clone()
    }

    #[test]
    fn clicking_the_mascot_starts_and_restarts_only_image_playback() {
        let (host, tui) = screen();
        host.modules
            .add_producer(crate::modules::transcript::Transcript::new())
            .unwrap();
        host.stream.write().unwrap().writer("welcome").emit(
            crate::block::Coord::default(),
            Arc::new(crate::content::WelcomeBlock {
                cwd: "project".into(),
                model: None,
                version: "test",
                heading: "Tips".into(),
                tips: Vec::new(),
                brand: Arc::new(crate::content::Brand::default()),
                note: None,
                model_setup: None,
                season: None,
            }),
        );
        {
            let mut m = host.moment.write().unwrap();
            m.caps.graphics = crate::caps::Graphics::ITerm2;
            m.now = Timestamp::millis(1000);
            m.input = "keep draft".into();
            m.caret = m.input.len();
        }
        let scene = host.compose((60, 24));
        let rect = crate::terminal_image::visible(&scene).unwrap().rect;
        tui.act(Action::ClickAt(rect.x + 1, rect.y + 1), &tui.client);
        assert_eq!(
            host.moment.read().unwrap().mascot_started,
            Some(Timestamp::millis(1000))
        );
        assert_eq!(
            crate::terminal_image::visible(&host.compose((60, 24)))
                .unwrap()
                .png,
            crate::terminal_image::Png::Static(crate::terminal_image::MASCOT_WAIT_PNG)
        );
        host.moment.write().unwrap().now = Timestamp::millis(1800);
        assert_eq!(
            crate::terminal_image::visible(&host.compose((60, 24)))
                .unwrap()
                .png,
            crate::terminal_image::Png::Static(crate::terminal_image::MASCOT_GO_PNG)
        );
        tui.act(Action::ClickAt(rect.x + 1, rect.y + 1), &tui.client);
        assert_eq!(
            host.moment.read().unwrap().mascot_started,
            Some(Timestamp::millis(1800))
        );
        assert_eq!(host.moment.read().unwrap().input, "keep draft");
        {
            let mut m = host.moment.write().unwrap();
            m.caps.graphics = crate::caps::Graphics::None;
            m.mascot_started = None;
        }
        host.compose((60, 24));
        tui.act(Action::ClickAt(rect.x + 1, rect.y + 1), &tui.client);
        assert!(
            host.moment.read().unwrap().mascot_started.is_none(),
            "pixel mascot stays static"
        );
        host.moment.write().unwrap().mascot_started = Some(Timestamp::millis(1800));
        host.switch_view();
        assert!(host.moment.read().unwrap().mascot_started.is_none());
    }

    #[test]
    fn dragging_from_the_composer_stays_inside_it() {
        for key in [Action::Backspace, Action::DeleteForward] {
            let (host, tui) = screen();
            {
                let mut m = host.moment.write().unwrap();
                m.input = "111英文 README：保留 AtomCode".into();
                m.caret = m.input.len();
            }
            host.compose((60, 24));
            let rect = host.field_rect().unwrap();
            tui.act(Action::SelectFrom(rect.x + 5, rect.y + 1), &tui.client);
            tui.act(Action::SelectTo(59, rect.bottom()), &tui.client);
            let selection = host.moment.read().unwrap().selection.unwrap();
            assert_eq!(selection.head.1, rect.y + 1);
            tui.act(key, &tui.client);
            assert_eq!(host.moment.read().unwrap().input, "111");
        }
    }

    #[test]
    fn composer_line_selection_excludes_the_prompt() {
        for text in ["alpha 中文 beta", "x"] {
            let (host, tui) = screen();
            {
                let mut m = host.moment.write().unwrap();
                m.input = text.into();
                m.caret = text.len();
            }
            host.compose((60, 24));
            let rect = host.field_rect().expect("composer");
            tui.act(Action::SelectLine(rect.x, rect.y + 1), &tui.client);
            let selection = host.moment.read().unwrap().selection.expect("selection");
            assert!(selection.anchor.0 >= rect.x + 2);
            assert!(selection.head.0 >= rect.x + 2);
            assert_eq!(host.compose((60, 24)).selected_text(&selection), text);
            tui.act(Action::Backspace, &tui.client);
            assert!(host.moment.read().unwrap().input.is_empty());
        }
    }

    #[test]
    fn transcript_selection_copies_user_text_without_its_display_prompt() {
        for text in ["你好世界", "❯ literal", "  indented"] {
            let (host, tui) = screen();
            host.modules
                .add_producer(crate::modules::transcript::Transcript::new())
                .unwrap();
            host.absorb(&atomcode_harness::session::SessionEvent::UserMessage {
                turn: 1,
                text: text.into(),
                images: Vec::new(),
            });
            let size = (60, 24);
            let frame = host.compose(size);
            let y = frame
                .rows()
                .iter()
                .position(|row| row.contains(text))
                .unwrap() as u16;
            tui.act(Action::SelectLine(3, y), &tui.client);
            assert_eq!(tui.surface.clipboard_text().as_deref(), Some(text));
            if text == "你好世界" {
                tui.act(Action::SelectWord(3, y), &tui.client);
                assert_eq!(tui.surface.clipboard_text().as_deref(), Some(text));
            }
            let moment = host.moment.read().unwrap();
            let row = host.block_view(size, &moment).unwrap().row_at(y).unwrap();
            let selected = crate::moment::StreamSelection {
                anchor: (0, row),
                head: (59, row),
                extended: false,
            };
            assert_eq!(host.block_text(size, &moment, &selected), text);
        }
    }

    #[test]
    fn backspace_erases_the_first_chinese_character_on_a_wrapped_visual_row() {
        let (host, tui) = screen();
        let text = "中文".repeat(45);
        for c in text.chars() {
            tui.act(Action::Insert(c), &tui.client);
        }
        host.compose((60, 24));
        let width = host.field_rect().unwrap().w;
        let start = text
            .char_indices()
            .find(|(at, _)| crate::modules::input::caret_row(&text, *at, width).0 == 1)
            .unwrap()
            .0;
        assert!(start > 0);
        let end = crate::text::step_caret(&text, start, true);
        tui.act(Action::CaretHome, &tui.client);
        for _ in text.get(..end).unwrap().chars() {
            tui.act(Action::CaretRight, &tui.client);
        }
        assert_eq!(host.moment.read().unwrap().caret, end);
        tui.act(Action::Backspace, &tui.client);
        let mut expected = text.clone();
        expected.replace_range(start..end, "");
        let m = host.moment.read().unwrap();
        assert_eq!(m.input, expected);
        assert_eq!(m.caret, start);
    }

    #[test]
    fn reading_and_paging_preserve_the_draft_and_live_scroll() {
        let (host, tui) = screen();
        host.modules
            .add_view(Arc::new(crate::module::Mounted::<
                crate::modules::sheet::SheetView,
            >::new()))
            .unwrap();
        host.modules
            .add_producer(crate::modules::transcript::Transcript::new())
            .unwrap();
        host.absorb(&atomcode_kernel::session::SessionEvent::AssistantMessage {
            turn: 1,
            round: 0,
            text: (0..200)
                .map(|i| format!("READ-LINE-{i}"))
                .collect::<Vec<_>>()
                .join("\n"),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        {
            let mut m = host.moment.write().unwrap();
            m.input = "草稿保留".into();
            m.caret = 3;
        }
        host.compose((60, 24));
        let expected = {
            let m = host.moment.read().unwrap();
            host.block_view((60, 24), &m)
                .unwrap()
                .rect
                .h
                .saturating_sub(1)
                .max(1) as usize
        };
        tui.act(Action::PageScroll(-1), &tui.client);
        assert_eq!(host.moment.read().unwrap().scroll.0, expected);
        tui.act(Action::ReadTranscript, &tui.client);
        let frame = host.compose((60, 24));
        assert!(frame.part("sheet").is_some());
        assert!(host.sheet_open());
        host.sheet_key(crate::surface::KeyPress::plain(crate::surface::Key::End));
        let end = host.compose((60, 24));
        assert!(end.rows().join("\n").contains("READ-LINE-199"));
        host.sheet_key(crate::surface::KeyPress::plain(crate::surface::Key::Esc));
        let m = host.moment.read().unwrap();
        assert!(m.sheet.is_none());
        assert_eq!(m.input, "草稿保留");
        assert_eq!(m.caret, 3);
        assert_eq!(m.scroll.0, expected);
    }

    #[test]
    fn backslash_enter_continues_at_the_caret_without_sending() {
        for (text, caret, expected) in [
            ("hello\\", 6, "hello\n"),
            ("中文\\后文", 7, "中文\n后文"),
            ("\\", 1, "\n"),
            ("hello\\\\", 7, "hello\\\n"),
        ] {
            let (host, tui) = screen();
            {
                let mut m = host.moment.write().unwrap();
                m.input = text.into();
                m.caret = caret;
            }
            assert!(!tui.act(Action::Submit, &tui.client));
            let m = host.moment.read().unwrap();
            assert_eq!(m.input, expected);
            assert_eq!(m.caret, caret);
            assert!(!m.turn_open);
        }
    }

    #[test]
    fn the_composer_menu_inserts_a_newline_at_the_caret() {
        let (host, tui) = screen();
        {
            let mut m = host.moment.write().unwrap();
            m.input = "前后".into();
            m.caret = "前".len();
        }
        host.compose((60, 24));
        let field = host.field_rect().unwrap();
        tui.open_composer_menu(field.x, field.y);
        let frame = host.compose((60, 24));
        let menu = frame.part("context-menu").unwrap();
        assert!(menu
            .lines
            .iter()
            .any(|line| line.plain().contains(&*t(Msg::MenuNewline))));
        assert!(!tui.run_menu_item("newline", &tui.client));
        assert_eq!(typed(&host), "前\n后");
        assert_eq!(host.moment.read().unwrap().caret, "前\n".len());
    }

    #[test]
    fn ctrl_c_copies_only_a_nonempty_selection() {
        let (host, tui) = screen();
        let key = crate::surface::KeyPress::ctrl('c');
        assert!(!tui.ctrl_c_copies_selection(key));
        {
            let mut m = host.moment.write().unwrap();
            m.selection = Some(crate::moment::Selection::at(2, 3));
        }
        assert!(!tui.ctrl_c_copies_selection(key));
        host.moment
            .write()
            .unwrap()
            .selection
            .as_mut()
            .unwrap()
            .head = (8, 3);
        assert!(tui.ctrl_c_copies_selection(key));
        assert!(!tui.ctrl_c_copies_selection(crate::surface::KeyPress::ch('c')));
        assert!(!tui.ctrl_c_copies_selection(crate::surface::KeyPress::ctrl('d')));
        {
            let mut m = host.moment.write().unwrap();
            m.turn_open = true;
            m.asking = Some(crate::moment::Ask::one(
                atomcode_harness::seams::Question::plain("approve?", &["yes", "no"]),
            ));
        }
        assert!(
            tui.ctrl_c_copies_selection(key),
            "approval does not take copy"
        );
        assert!(!tui.act(Action::CopySelection, &tui.client));
        let m = host.moment.read().unwrap();
        assert!(m.turn_open);
        assert!(!m.stopping);
        assert!(!m.quit_armed);
        assert!(m.asking.is_some());
    }

    struct RemotePasteSurface;
    impl Surface for RemotePasteSurface {
        fn describe(&self) -> String {
            "remote paste".into()
        }
        fn size(&self) -> (u16, u16) {
            (60, 24)
        }
        fn present(&self, _: &crate::frame::Frame) {}
        fn remote_clipboard(&self) -> bool {
            true
        }
        fn clipboard_text(&self) -> Option<String> {
            panic!("must not read server clipboard")
        }
        fn clipboard_image(&self) -> Option<atomcode_kernel::message::ImageContent> {
            panic!("must not read server clipboard")
        }
    }

    #[test]
    fn every_paste_gesture_over_ssh_gives_one_plain_hint_without_reading_a_clipboard() {
        let (host, tui) = assemble(Arc::new(RemotePasteSurface));
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "draft 中文".into();
            moment.caret = moment.input.len();
        }
        let before = host.stream.read().unwrap().len();
        for _ in 0..3 {
            assert!(!tui.act(Action::AttachImage, &tui.client));
            assert!(!tui.run_menu_item("paste", &tui.client));
            assert!(!tui.paste_clipboard_text(&tui.client));
            assert!(!host.moment.read().unwrap().notice.as_ref().unwrap().refused);
        }
        assert_eq!(host.moment.read().unwrap().input, "draft 中文");
        // Receiving actual pasted text still edits the composer normally.
        assert!(!tui.act(Action::Paste("远端粘贴".into()), &tui.client));
        assert_eq!(host.stream.read().unwrap().len(), before);
        let moment = host.moment.read().unwrap();
        assert!(moment.input.contains("draft 中文"));
        assert!(moment.input.contains("远端粘贴"));
        let notice = moment.notice.as_ref().unwrap();
        assert_eq!(notice.text, t(Msg::ClipboardRemoteText));
        assert!(!notice.refused);
    }

    /// A clipboard whose owner did not answer is not an empty clipboard: every
    /// paste gesture says the owner is not answering, and none of them claims
    /// there was no picture or no text — or leaves the composer touched.
    #[test]
    fn every_paste_gesture_says_when_the_clipboard_owner_did_not_answer() {
        let headless = Headless::new(60, 24);
        let (host, tui) = assemble(headless.clone());
        headless.set_clipboard_text("在剪贴板里，但读不出来");
        headless.set_clipboard_unresponsive(true);
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "draft".into();
            moment.caret = moment.input.len();
        }
        let last_said = || {
            let stream = host.stream.read().unwrap();
            let slot = stream.slots().last().expect("something was said");
            let (_, rows) = slot.rows_at(&crate::block::RenderCtx::bare(60));
            rows.map(|rows| rows.iter().map(|row| row.plain()).collect::<String>())
                .unwrap_or_default()
        };
        let unresponsive = t(Msg::ClipboardUnresponsive);

        assert!(!tui.act(Action::AttachImage, &tui.client));
        assert!(last_said().contains(unresponsive.as_ref()), "Ctrl+V");
        let before = host.stream.read().unwrap().len();
        // Cmd+V with nothing the terminal could paste: the picture's door.
        assert!(!tui.act(Action::Paste(String::new()), &tui.client));
        assert_eq!(host.stream.read().unwrap().len(), before + 1, "empty paste");
        assert!(last_said().contains(unresponsive.as_ref()), "empty paste");
        for gesture in ["middle", "menu"] {
            host.moment.write().unwrap().notice = None;
            let _ = match gesture {
                "middle" => tui.paste_clipboard_text(&tui.client),
                _ => tui.run_menu_item("paste", &tui.client),
            };
            let moment = host.moment.read().unwrap();
            assert_eq!(
                moment.notice.as_ref().unwrap().text,
                unresponsive,
                "{gesture}"
            );
        }
        assert_eq!(host.moment.read().unwrap().input, "draft");
        // Whitespace the terminal pasted is the person's text, not the
        // picture's door: it goes in even while the clipboard is not answering.
        assert!(!tui.act(Action::Paste("  ".into()), &tui.client));
        assert_eq!(host.moment.read().unwrap().input, "draft  ");

        // Once it answers again, the same gestures paste as before.
        headless.set_clipboard_unresponsive(false);
        tui.paste_clipboard_text(&tui.client);
        assert!(host
            .moment
            .read()
            .unwrap()
            .input
            .contains("在剪贴板里，但读不出来"));
    }

    /// What people who copy with a drag paste with: the middle button, the
    /// menu's 粘贴, and Ctrl+V with text on the clipboard — all into the
    /// composer. Ctrl+V said 「剪贴板里没有图片」 where the terminal passes the
    /// chord on.
    #[test]
    fn text_on_the_clipboard_is_pasted_by_every_paste_gesture() {
        for gesture in ["middle", "menu", "ctrl-v"] {
            let (host, tui) = screen();
            tui.surface.copy("复制来的一句");
            let _ = match gesture {
                "middle" => tui.paste_clipboard_text(&tui.client),
                "menu" => tui.run_menu_item("paste", &tui.client),
                _ => tui.act(Action::AttachImage, &tui.client),
            };
            assert_eq!(typed(&host), "复制来的一句", "{gesture}");
        }
    }

    #[test]
    fn pasting_in_the_work_panel_does_not_edit_the_running_turns_draft() {
        use crate::sheet::{Doc, DocTab, List, Page, Row, Sheet};

        let (host, tui) = screen();
        host.modules
            .add_view(Arc::new(crate::module::Mounted::<
                crate::modules::sheet::SheetView,
            >::new()))
            .unwrap();
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "my next message".into();
            moment.caret = moment.input.len();
            moment.turn_open = true;
        }
        assert!(host.open_sheet(Sheet::list(List::new(
            "work",
            "",
            vec![Row::new("/work see bg-52", "bg-52")],
        ))));
        tui.act(Action::Paste("bg-52\n".into()), &tui.client);
        tui.surface.copy("local filter");
        tui.run_menu_item("paste", &tui.client);
        {
            let moment = host.moment.read().unwrap();
            let Some(Page::List(list)) = moment.sheet.as_ref().map(|sheet| &sheet.page) else {
                panic!("expected the work list");
            };
            assert_eq!(list.query, "bg-52local filter");
            assert_eq!(moment.input, "my next message");
        }
        assert!(host.open_sheet(Sheet::doc(Doc::new(
            "work",
            Vec::new(),
            vec![DocTab::plain("output".into())],
        ))));
        tui.act(Action::Paste("ignored in the reader".into()), &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "my next message");
    }

    #[test]
    fn a_right_click_menu_survives_release_drag_and_wheel_events() {
        use crate::surface::Click;
        for in_composer in [false, true] {
            let (host, tui) = screen();
            host.compose((60, 24));
            let (x, y) = if in_composer {
                let field = host.field_rect().unwrap();
                (field.x, field.y)
            } else {
                (5, 2)
            };
            assert_eq!(
                tui.pointer_in_menu(Click::RightPress, x, y, &tui.client),
                Some(false)
            );
            assert!(host.context_menu_open());
            for event in [
                Click::Release,
                Click::Drag,
                Click::WheelUp,
                Click::WheelDown,
            ] {
                tui.pointer_in_menu(event, x, y, &tui.client);
                assert!(
                    host.context_menu_open(),
                    "{event:?}, composer={in_composer}"
                );
            }
            // A real press outside remains a dismissal.
            tui.pointer_in_menu(Click::Press, 0, 0, &tui.client);
            assert!(!host.context_menu_open());
        }
    }

    /// Right-click over the conversation offers copy and paste whether or not
    /// anything is selected — a terminal's own menu — and copy with nothing
    /// selected says so instead of copying the composer.
    #[test]
    fn the_conversation_s_menu_has_copy_and_paste() {
        let (host, tui) = screen();
        host.moment.write().expect("moment poisoned").input = "草稿".into();
        tui.open_composer_menu(5, 2);
        let menu = host.compose((60, 24));
        let drawn: Vec<String> = menu
            .part("context-menu")
            .expect("a menu opens with nothing selected")
            .lines
            .iter()
            .map(|l| l.plain())
            .collect();
        let all = drawn.join("\n");
        assert!(
            all.contains(&*t(Msg::MenuCopy))
                && !all.contains(&*t(Msg::MenuCopySelection))
                && all.contains(&*t(Msg::MenuPaste)),
            "{all}"
        );
        tui.run_menu_item("copy-selected", &tui.client);
        assert_eq!(
            tui.surface.clipboard_text(),
            None,
            "the composer is not what a press over the conversation copies"
        );
    }
}

#[cfg(test)]
mod skills_menu_tests {
    use super::*;

    fn screen() -> (Arc<Host>, Tui) {
        let (host, tui) = assemble(Headless::new(80, 24));
        let _locale = crate::i18n::test_lock();
        crate::i18n::set_locale(crate::i18n::Locale::ZhCn);
        let skill_usage =
            crate::i18n::product::t(crate::i18n::product::Msg::CmdCatalogSkillUsage).into_owned();
        tui.client.follow("lead");
        tui.client.describe(&AgentDescription {
            session: "lead".into(),
            commands: vec![
                atomcode_kernel::agent::CommandDescription {
                    name: "skills".into(),
                    usage: Some("[名字… [给它们的话]]".into()),
                    summary: "浏览技能".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                },
                atomcode_kernel::agent::CommandDescription {
                    name: "brainstorming".into(),
                    usage: Some(skill_usage.clone()),
                    summary: "先梳理需求".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                },
                atomcode_kernel::agent::CommandDescription {
                    name: "code".into(),
                    usage: Some(skill_usage),
                    summary: "实现代码".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                },
                atomcode_kernel::agent::CommandDescription {
                    name: "init".into(),
                    usage: None,
                    summary: "生成项目说明".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                },
                atomcode_kernel::agent::CommandDescription {
                    name: "worklog".into(),
                    usage: Some("[日期]".into()),
                    summary: "生成工作复盘".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        host.commands
            .add(Arc::new(crate::commands::AgentCatalogCommands {
                client: tui.client.clone(),
            }))
            .unwrap();
        (host, tui)
    }

    fn type_line(host: &Host, line: &str) {
        let mut m = host.moment.write().expect("moment poisoned");
        m.input = line.into();
        m.caret = line.len();
    }

    #[test]
    fn update_progress_amends_one_card_and_freezes_only_on_completion() {
        use crate::update::{ProgressDisplay, ProgressFrame};
        let (host, tui) = screen();
        let tui = Arc::new(tui);
        let display = UpgradeProgressDisplay {
            tui: Arc::downgrade(&tui),
            block: Mutex::new(None),
        };
        for n in 0..100 {
            display.draw(
                ProgressFrame {
                    title: format!("step {n}"),
                    ..Default::default()
                },
                false,
            );
        }
        let before = host.stream.read().unwrap().len();
        assert_eq!(
            host.stream
                .read()
                .unwrap()
                .slots()
                .iter()
                .filter(|slot| slot.block().content.kind() == "upgrade_progress")
                .count(),
            1
        );
        display.draw(
            ProgressFrame {
                title: "done".into(),
                ..Default::default()
            },
            true,
        );
        assert!(display.block.lock().unwrap().is_none());
        assert_eq!(host.stream.read().unwrap().len(), before);
        display.draw(
            ProgressFrame {
                title: "next update".into(),
                ..Default::default()
            },
            false,
        );
        assert_eq!(host.stream.read().unwrap().len(), before + 1);
        display.finish();
        assert!(display.block.lock().unwrap().is_none());
    }

    #[test]
    fn ctrl_c_discards_a_draft_without_stopping_or_arming_exit() {
        for running in [false, true] {
            let (host, tui) = screen();
            {
                let mut m = host.moment.write().unwrap();
                m.input = "history text".into();
                m.caret = m.input.len();
                m.draft = "old draft".into();
                m.history = Arc::new(vec!["history text".into()]);
                m.history_at = Some(0);
                m.pastes = Arc::new(vec!["paste body".into()]);
                m.turn_open = running;
                m.activity = if running {
                    crate::moment::Activity::Working
                } else {
                    crate::moment::Activity::Idle
                };
                m.quit_armed = true;
                m.attachments.add(atomcode_kernel::message::ImageContent {
                    media_type: "image/png".into(),
                    data: "test".into(),
                });
            }
            assert!(!tui.act(Action::Cancel, &tui.client));
            let m = host.moment.read().unwrap();
            assert!(
                m.input.is_empty()
                    && m.draft.is_empty()
                    && m.pastes.is_empty()
                    && m.attachments.is_empty()
            );
            assert_eq!(m.caret, 0);
            assert!(m.history_at.is_none() && m.search.is_none());
            assert!(!m.quit_armed && !m.eof_armed && !m.stopping);
            assert_eq!(m.turn_open, running);
            assert_eq!(m.history.len(), 1, "history records are retained");
        }
    }

    #[test]
    fn ctrl_c_clears_attachment_only_drafts_and_requires_fresh_exit_presses() {
        let (host, tui) = screen();
        host.moment
            .write()
            .unwrap()
            .attachments
            .add(atomcode_kernel::message::ImageContent {
                media_type: "image/png".into(),
                data: "test".into(),
            });
        assert!(!tui.act(Action::Cancel, &tui.client));
        assert!(!host.moment.read().unwrap().quit_armed);
        assert!(
            !tui.act(Action::Cancel, &tui.client),
            "empty line first press only arms"
        );
        assert!(
            tui.act(Action::Cancel, &tui.client),
            "empty line second press exits"
        );
    }

    #[test]
    fn eof_deletes_unicode_and_does_not_exit_at_draft_end() {
        let (host, tui) = screen();
        type_line(&host, "甲乙\n丙");
        host.moment.write().unwrap().caret = 0;
        assert!(!tui.act(Action::EndOfInput, &tui.client));
        assert_eq!(host.moment.read().unwrap().input, "乙\n丙");
        host.moment.write().unwrap().caret = "乙\n丙".len();
        for _ in 0..3 {
            assert!(!tui.act(Action::EndOfInput, &tui.client));
        }
        assert_eq!(host.moment.read().unwrap().input, "乙\n丙");
    }

    #[test]
    fn eof_requires_its_own_second_press_and_editing_disarms_it() {
        let (_host, tui) = screen();
        assert!(!tui.act(Action::EndOfInput, &tui.client));
        assert!(tui.act(Action::EndOfInput, &tui.client));
        tui.act(Action::Insert('x'), &tui.client);
        tui.act(Action::Backspace, &tui.client);
        assert!(!tui.act(Action::EndOfInput, &tui.client));
        assert!(!tui.act(Action::Cancel, &tui.client));
        assert!(!tui.act(Action::EndOfInput, &tui.client));
    }

    #[test]
    fn eof_confirmation_expires_and_attachments_protect_the_draft() {
        let (host, tui) = screen();
        assert!(!tui.act(Action::EndOfInput, &tui.client));
        host.moment.write().unwrap().now = Timestamp::millis(3000);
        assert!(!tui.act(Action::EndOfInput, &tui.client));
        {
            let mut m = host.moment.write().unwrap();
            m.attachments.add(atomcode_kernel::message::ImageContent {
                media_type: "image/png".into(),
                data: "test".into(),
            });
        }
        for _ in 0..3 {
            assert!(!tui.act(Action::EndOfInput, &tui.client));
        }
        assert!(!host.moment.read().unwrap().eof_armed);
    }

    #[test]
    fn eof_does_not_exit_while_running_or_answering() {
        let (host, tui) = screen();
        host.moment.write().unwrap().stopping = true;
        for _ in 0..3 {
            assert!(!tui.act(Action::EndOfInput, &tui.client));
        }
        assert!(!tui.answer_question(crate::surface::KeyPress::ctrl('d'), None, None));
        assert!(!tui.team_key(crate::surface::KeyPress::ctrl('d')));
    }

    #[test]
    fn emacs_line_editing_keeps_other_lines() {
        let (host, tui) = screen();
        type_line(&host, "first\n甲乙\nlast");
        host.moment.write().unwrap().caret = "first\n甲".len();
        tui.act(Action::CaretHome, &tui.client);
        assert_eq!(host.moment.read().unwrap().caret, 6);
        tui.act(Action::CaretEnd, &tui.client);
        assert_eq!(host.moment.read().unwrap().caret, "first\n甲乙".len());
        tui.act(Action::DeleteToStart, &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "first\n\nlast");
        tui.act(Action::DeleteToEnd, &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "first\nlast");
    }

    #[test]
    fn all_deletion_actions_leave_history_browsing() {
        for action in [Action::DeleteForward, Action::DeleteToEnd, Action::Clear] {
            let (host, tui) = screen();
            type_line(&host, "/skills");
            host.moment.write().unwrap().history_at = Some(0);
            tui.act(action, &tui.client);
            assert_eq!(host.moment.read().unwrap().history_at, None);
        }
    }

    /// The keys as a terminal reports them, through the shipped bindings.
    #[test]
    fn ctrl_and_alt_move_and_delete_by_word() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let (host, tui) = screen();
        let keys = crate::keymap::Keys::new();
        keys.add(&crate::keymap::Default_).unwrap();
        let hit = |code, mods| {
            let input = crate::surface::from_crossterm(Event::Key(KeyEvent::new(code, mods)));
            let Some(crate::surface::Input::Key(press)) = input else {
                panic!("not a key: {input:?}")
            };
            tui.act(keys.resolve(press).expect("bound"), &tui.client);
            let m = host.moment.read().unwrap();
            (m.input.clone(), m.caret)
        };
        let (ctrl, alt) = (KeyModifiers::CONTROL, KeyModifiers::ALT);
        let line = "fix login";
        for (code, mods) in [
            (KeyCode::Left, ctrl),
            (KeyCode::Left, alt),
            (KeyCode::Char('b'), alt),
        ] {
            type_line(&host, line);
            assert_eq!(hit(code, mods), (line.into(), 4));
        }
        for (code, mods) in [
            (KeyCode::Right, ctrl),
            (KeyCode::Right, alt),
            (KeyCode::Char('f'), alt),
        ] {
            host.moment.write().unwrap().caret = 0;
            assert_eq!(hit(code, mods), (line.into(), 3));
        }
        for (code, mods) in [
            (KeyCode::Backspace, ctrl),
            (KeyCode::Backspace, alt),
            (KeyCode::Char('w'), ctrl),
        ] {
            type_line(&host, line);
            assert_eq!(hit(code, mods), ("fix ".into(), 4));
        }
        // A plain Backspace over some SSH links is `^H`: one character.
        type_line(&host, line);
        assert_eq!(hit(KeyCode::Char('h'), ctrl).0, "fix logi");
        // The line above is left alone.
        type_line(&host, "first line\nsecond");
        assert_eq!(hit(KeyCode::Char('w'), ctrl).0, "first line\n");
        assert_eq!(hit(KeyCode::Char('w'), ctrl).0, "first line");
        // A caret in the middle keeps what follows it.
        type_line(&host, "请修复，页面");
        host.moment.write().unwrap().caret = "请修复，".len();
        assert_eq!(hit(KeyCode::Char('w'), ctrl).0, "请修复页面");
    }

    #[test]
    fn deleting_a_word_takes_an_image_marker_whole_from_anywhere_in_it() {
        let (host, tui) = screen();
        let (before, marker, after) = ("看 ", "[Image #7]", " 这里");
        for inside in 1..=marker.len() {
            type_line(&host, &format!("{before}{marker}{after}"));
            host.moment.write().unwrap().caret = before.len() + inside;
            tui.act(Action::DeleteWord, &tui.client);
            let m = host.moment.read().unwrap();
            assert_eq!(m.input, format!("{before}{after}"), "{inside} bytes in");
            assert_eq!(m.caret, before.len());
        }
        // In front of the marker, the word before it goes and the marker stays.
        type_line(&host, &format!("{before}{marker}"));
        host.moment.write().unwrap().caret = before.len();
        tui.act(Action::DeleteWord, &tui.client);
        assert_eq!(host.moment.read().unwrap().input, marker);
    }

    #[test]
    fn up_and_down_keep_their_column_past_a_short_row() {
        let (host, tui) = screen();
        let text = "first line\na\nthird line";
        let caret = || host.moment.read().unwrap().caret;
        type_line(&host, text);
        tui.act(Action::CaretUp, &tui.client);
        assert_eq!(caret(), "first line\na".len());
        tui.act(Action::CaretUp, &tui.client);
        assert_eq!(caret(), "first line".len());
        tui.act(Action::CaretDown, &tui.client);
        tui.act(Action::CaretDown, &tui.client);
        assert_eq!(caret(), text.len());
        // Moving sideways picks a new column.
        tui.act(Action::CaretUp, &tui.client);
        tui.act(Action::CaretLeft, &tui.client);
        tui.act(Action::CaretUp, &tui.client);
        assert_eq!(caret(), 0);
        // So does a caret put somewhere without a key, as a click does.
        type_line(&host, text);
        tui.act(Action::CaretUp, &tui.client);
        host.moment.write().unwrap().caret = "first line\na\nth".len();
        tui.act(Action::CaretUp, &tui.client);
        tui.act(Action::CaretUp, &tui.client);
        assert_eq!(caret(), 2);
        // And a line recalled from the history starts afresh.
        assert!(host.moment.read().unwrap().caret_goal.is_some());
        host.moment.write().unwrap().history = Arc::new(vec!["older".into()]);
        tui.act(Action::CaretUp, &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "older");
        assert_eq!(host.moment.read().unwrap().caret_goal, None);
    }

    #[test]
    fn vertical_history_recall_clears_a_previous_completion_menu() {
        let (host, tui) = screen();
        type_line(&host, "/skills ");
        tui.refresh_menu();
        assert!(host.menu_selected().is_some());
        {
            let mut moment = host.moment.write().unwrap();
            moment.history = Arc::new(vec!["/init".into(), "/skills ".into()]);
            moment.history_at = Some(1);
            moment.caret = 0;
        }
        tui.act(Action::CaretUp, &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "/init");
        assert!(host.menu_selected().is_none());
    }

    #[test]
    fn display_titles_filter_both_skill_menus_but_complete_the_identifier() {
        let (host, tui) = screen();
        let mut description = tui.client.described().unwrap();
        description
            .commands
            .iter_mut()
            .find(|c| c.name == "code")
            .unwrap()
            .summary = "玲珑打包技能 · 实现代码".into();
        tui.client.describe(&description);
        for (typed, selected) in [("$玲珑", "$code"), ("/skills 玲珑", "skills code")] {
            type_line(&host, typed);
            tui.refresh_menu();
            assert_eq!(host.menu_selected().as_deref(), Some(selected));
        }
        tui.complete_skill("code");
        assert_eq!(host.moment.read().unwrap().input, "$code ");
    }

    #[test]
    fn skills_filters_in_a_second_level_menu() {
        let (host, tui) = screen();
        type_line(&host, "/skills ");
        tui.refresh_menu();
        assert_eq!(
            host.menu_selected().as_deref(),
            Some("skills brainstorming")
        );

        type_line(&host, "/skills co");
        tui.refresh_menu();
        assert_eq!(host.menu_selected().as_deref(), Some("skills code"));

        type_line(&host, "/skills od");
        tui.refresh_menu();
        assert_eq!(
            host.menu_selected().as_deref(),
            Some("skills code"),
            "the option filter is a substring search, not only a prefix search"
        );
    }

    #[test]
    fn a_leading_dollar_or_yen_opens_the_same_fuzzy_skill_menu() {
        let (host, tui) = screen();
        type_line(&host, "￥");
        tui.refresh_menu();
        assert!(host.menu_open());

        for typed in ["$od", "¥od", "￥od"] {
            type_line(&host, typed);
            tui.refresh_menu();
            assert_eq!(
                host.menu_selected().as_deref(),
                Some("$code"),
                "{typed:?} should find code"
            );
        }

        for typed in [
            "use $od",
            "use ¥od",
            "use ￥od",
            "$code task",
            "¥code task",
            "￥code task",
        ] {
            type_line(&host, typed);
            tui.refresh_menu();
            assert!(
                !host.menu_open(),
                "{typed:?} must not keep the skill picker open"
            );
        }
    }

    #[test]
    fn taking_a_yen_skill_match_normalises_it_to_dollar() {
        let (host, tui) = screen();
        for typed in ["¥od", "￥od"] {
            type_line(&host, typed);
            tui.refresh_menu();
            assert!(!tui.take_command("$code", &tui.client));
            let m = host.moment.read().expect("moment poisoned");
            assert_eq!(m.input, "$code ");
            assert_eq!(m.caret, m.input.len());
            drop(m);
            assert!(!host.menu_open(), "the following words are the skill task");
        }
    }

    #[test]
    fn a_committed_skill_prefix_uses_the_skills_gateway() {
        assert_eq!(skill_prefix("$玲珑打包技能"), Some("玲珑打包技能"));
        assert_eq!(
            skill_command("$玲珑打包技能 打包应用", |name| name
                == "玲珑打包技能"),
            Some("/skills 玲珑打包技能 打包应用".into())
        );
        let known = |name: &str| name == "code";
        assert_eq!(skill_command("$code", known), Some("/skills code".into()));
        assert_eq!(
            skill_command("¥code fix the test", known),
            Some("/skills code fix the test".into())
        );
        assert_eq!(
            skill_command("$code $review fix  the test", known),
            Some("/skills code $review fix  the test".into())
        );
        assert_eq!(
            skill_command("¥code ¥review task", known),
            Some("/skills code ¥review task".into())
        );
        assert_eq!(
            skill_command("￥code ￥review task", known),
            Some("/skills code ￥review task".into())
        );
        assert_eq!(
            skill_command("$code $unknown task", known),
            Some("/skills code $unknown task".into()),
            "the gateway must reject the explicit second reference"
        );
        assert_eq!(skill_command("use $code", known), None);
        assert_eq!(skill_command("$", known), None);
        assert_eq!(skill_command("¥", known), None);
        assert_eq!(
            skill_command("$unknown", known),
            None,
            "an unknown dollar word remains an ordinary message"
        );
    }

    #[test]
    fn taking_a_skill_completes_the_task_instead_of_sending_it() {
        let (host, tui) = screen();
        assert!(!tui.take_command("skills code", &tui.client));
        let m = host.moment.read().expect("moment poisoned");
        assert_eq!(m.input, "/skills code ");
        assert_eq!(m.caret, m.input.len());
        drop(m);
        assert!(!host.menu_open(), "the next words are the skill's task");
    }

    #[test]
    fn successful_skill_gateway_shows_spelling_hints_without_echoing_acknowledgements() {
        let (host, tui) = screen();
        let description = tui.client.described().unwrap();
        for (line, expects_notice) in [
            ("/skills code brainstormnig task", true),
            ("/skills code BRAINSTORMING task", true),
            ("/skills code fix brainstormnig later", false),
            ("/skills code $brainstormnig task", false),
            ("/skills code brainstorming task", false),
            ("/code brainstormnig task", false),
        ] {
            let before = host.stream.read().unwrap().slots().len();
            tui.client
                .view
                .lock()
                .unwrap()
                .turn_invocations
                .insert("spelling".into(), line.into());
            tui.on_event(AgentEvent::Invoked {
                id: "spelling".into(),
                output: "ordinary acknowledgement".into(),
                queued: false,
                failed: Some(false),
            });
            let stream = host.stream.read().unwrap();
            assert_eq!(
                stream.slots().len(),
                before + usize::from(expects_notice),
                "{line}"
            );
            if expects_notice {
                let expected =
                    crate::commands::skill_spelling_notice(&description.commands, line).unwrap();
                assert!(expected.contains("brainstorming"));
                let said = crate::content::CommandSaid {
                    text: expected,
                    refused: false,
                };
                assert_eq!(
                    stream.slots().last().unwrap().block().content_hash(),
                    crate::block::Content::content_hash(&said)
                );
            }
        }
    }

    #[test]
    fn a_skill_command_defers_to_its_committed_user_message() {
        let (host, _) = screen();
        assert!(host.commands.starts_turn("/code fix the test"));
        assert!(host.commands.starts_turn("/brainstorming"));
        assert!(host.commands.starts_turn("/skills code fix the test"));
        assert!(!host.commands.starts_turn("/skills"));
        assert!(!host.commands.starts_turn("/skills unknown fix the test"));
        assert!(host.commands.starts_turn("/init"));
        assert!(host.commands.starts_turn("/worklog"));
        assert!(host.commands.starts_turn("/worklog yesterday"));
    }
}

/// The four disk `args:` states as the slash menu routes them on Enter.
/// One test per state, so a routing regression names itself. The
/// assertion is always on the routing *decision*: whether the pick
/// completes onto the line (the person still needs to type an argument
/// and press Enter again) or dispatches as-is (the person's one Enter
/// runs the command, and the dispatch itself decides whether to refuse).
///
/// `Required` and `Optional` both complete onto the line: the person picked
/// the command to type an argument, so the first Enter opens the argument's
/// slot and the dispatch refuses only when they submit it still bare. `None`
/// and `Unspecified` dispatch as-is — neither one takes an argument.
///
/// The `Required` refusal (bare submission after completion) is asserted in
/// [`crate::command::tests`] against `Commands::dispatch` directly; here we
/// only verify the routing that puts the command on the line first.
#[cfg(test)]
mod args_requirement_menu_tests {
    use super::*;
    use crate::command::{Command, CommandSet, Outcome};
    use atomcode_kernel::agent::ArgsRequirement;

    /// The owning set these picks route into. A completion never reaches it;
    /// a dispatch does (and the dispatch is what may then refuse). It records
    /// nothing — the routing is observed through the moment's history, which
    /// `remember_command` writes synchronously before the dispatch is spawned.
    struct Owned(&'static [Command]);
    #[async_trait]
    impl CommandSet for Owned {
        fn id(&self) -> &'static str {
            "owned"
        }
        fn commands(&self) -> Vec<Command> {
            self.0.to_vec()
        }
        async fn run(&self, _name: &str, _args: &str, _ctx: &Context) -> Outcome {
            Outcome::Said("ok".into())
        }
    }

    /// Assemble a screen with a single command carrying the given disk
    /// declaration. `require_arg` stays `false` — that flag is about the
    /// front end's own judgement (`goal`, `skills` with a populated
    /// sub-menu), and this test module only exercises the disk signal.
    fn screen_with(requirement: ArgsRequirement) -> (Arc<Host>, Tui) {
        let (host, tui) = assemble(Headless::new(80, 24));
        let cmd = Command::new("cmd", "does a thing").with_args_requirement(requirement);
        host.commands
            .add(Arc::new(Owned(
                Box::leak(Box::new([cmd])) as &'static [Command]
            )))
            .unwrap();
        (host, tui)
    }

    fn type_line(host: &Host, line: &str) {
        let mut m = host.moment.write().expect("moment poisoned");
        m.input = line.into();
        m.caret = line.len();
        Arc::make_mut(&mut m.history).clear();
        m.history_at = None;
    }

    #[tokio::test]
    async fn enter_on_a_description_match_completes_before_dispatch() {
        let (host, tui) = screen_with(ArgsRequirement::None);
        type_line(&host, "/thing");
        tui.refresh_menu();
        assert_eq!(host.menu_selected().as_deref(), Some("cmd"));
        assert!(!tui.take_command("cmd", &tui.client));
        let m = host.moment.read().expect("moment poisoned");
        assert_eq!(m.input, "/cmd");
        assert!(m.history.is_empty());
    }

    #[tokio::test]
    async fn optional_bare_pick_completes_onto_the_line() {
        let (host, tui) = screen_with(ArgsRequirement::Optional);
        type_line(&host, "/cmd");
        assert!(
            !tui.take_command("cmd", &tui.client),
            "the pick does not report a dispatch"
        );
        let m = host.moment.read().expect("moment poisoned");
        assert_eq!(
            m.input, "/cmd ",
            "Optional + bare → line completed onto the trailing space"
        );
        assert_eq!(
            m.caret,
            m.input.len(),
            "caret past the space, ready to type"
        );
        assert!(
            m.history.is_empty(),
            "completing must not dispatch — the argument is still to be typed"
        );
    }

    #[tokio::test]
    async fn none_bare_pick_dispatches_onto_the_line() {
        // `None` is the declaration that the command takes no argument at all,
        // so a bare pick runs it immediately — completing it onto the line
        // would leave the person staring at an argument slot that cannot be
        // filled. `Unspecified` shares the route: the disk is silent there
        // too, and legacy commands must keep dispatching on one Enter.
        for requirement in [ArgsRequirement::None, ArgsRequirement::Unspecified] {
            let (host, tui) = screen_with(requirement);
            type_line(&host, "/cmd");
            assert!(!tui.take_command("cmd", &tui.client));
            let m = host.moment.read().expect("moment poisoned");
            assert_eq!(
                m.input, "",
                "{requirement:?} + bare → dispatch path clears the line"
            );
            assert!(
                !m.history.is_empty(),
                "{requirement:?} + bare → dispatches on one Enter, does not complete"
            );
        }
    }

    /// The guard that decides between the two routes: a line holding only the
    /// command's name completes, a line with something after it dispatches and
    /// must not overwrite what the person already typed.
    #[tokio::test]
    async fn optional_pick_with_typed_arguments_dispatches() {
        let (host, tui) = screen_with(ArgsRequirement::Optional);
        type_line(&host, "/cmd hello world");
        assert!(!tui.take_command("cmd", &tui.client));
        let m = host.moment.read().expect("moment poisoned");
        assert!(
            !m.history.is_empty(),
            "typed arguments must dispatch, not re-complete onto the line"
        );
    }

    #[tokio::test]
    async fn required_bare_pick_completes_onto_the_line() {
        // The person picked a required command to type its argument, so the
        // first Enter opens the argument's slot rather than refusing — the
        // refusal comes when they submit it still bare (see
        // `crate::command::tests` against `Commands::dispatch`).
        let (host, tui) = screen_with(ArgsRequirement::Required);
        type_line(&host, "/cmd");
        assert!(
            !tui.take_command("cmd", &tui.client),
            "the pick does not report a dispatch — the argument is still to be typed"
        );
        let m = host.moment.read().expect("moment poisoned");
        assert_eq!(
            m.input, "/cmd ",
            "Required + bare → line completed onto the trailing space"
        );
        assert_eq!(
            m.caret,
            m.input.len(),
            "caret past the space, ready to type"
        );
        assert!(
            m.history.is_empty(),
            "completing must not dispatch — the argument is still to be typed"
        );
    }

    #[tokio::test]
    async fn completion_trailing_space_follows_the_declaration() {
        // A name completed onto the line gets a trailing space only when
        // something belongs after it: the disk's `optional` / `required` and
        // the front end's own `takes` do, `None` and `Unspecified` do not.
        for (requirement, expects_space) in [
            (ArgsRequirement::Optional, true),
            (ArgsRequirement::Required, true),
            (ArgsRequirement::None, false),
            (ArgsRequirement::Unspecified, false),
        ] {
            let (host, tui) = screen_with(requirement);
            type_line(&host, "/cmd");
            tui.complete_command("cmd");
            let m = host.moment.read().expect("moment poisoned");
            assert_eq!(
                m.input,
                if expects_space { "/cmd " } else { "/cmd" },
                "{requirement:?} → trailing space {expects_space}"
            );
        }
    }

    #[tokio::test]
    async fn unspecified_bare_pick_dispatches_as_before() {
        // The legacy shape. Every command that predates the `args:`
        // declaration lands here, and this is the path that must not
        // change under this feature — a person's Enter on a legacy
        // command runs the command, exactly as before.
        let (host, tui) = screen_with(ArgsRequirement::Unspecified);
        type_line(&host, "/cmd");
        assert!(!tui.take_command("cmd", &tui.client));
        let m = host.moment.read().expect("moment poisoned");
        assert!(m.input.is_empty(), "Unspecified + bare → dispatch path");
        assert!(
            !m.history.is_empty(),
            "a legacy command still dispatches on one Enter — the load-bearing path"
        );
    }
}

#[cfg(test)]
mod conversation_mouse_tests {
    use super::*;
    use std::time::{Duration, Instant};
    struct HeldCopy {
        entered: std::sync::mpsc::Sender<String>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl Surface for HeldCopy {
        fn describe(&self) -> String {
            "held copy".into()
        }
        fn size(&self) -> (u16, u16) {
            (80, 24)
        }
        fn present(&self, _: &crate::frame::Frame) {}
        fn copy(&self, text: &str) -> crate::surface::Copied {
            self.entered.send(text.into()).unwrap();
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2));
            crate::surface::Copied::Here
        }
    }
    #[test]
    fn clipboard_waits_do_not_block_the_ui_and_copies_finish_in_order() {
        let (entered, entries) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel();
        let (host, tui) = assemble(Arc::new(HeldCopy {
            entered,
            release: Mutex::new(held),
        }));
        let (wake, mut events) = mpsc::unbounded_channel();
        *tui.wake.lock().unwrap() = Some(wake);
        let started = Instant::now();
        tui.copy_text("first".into(), "first copied".into());
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(
            entries.recv_timeout(Duration::from_secs(1)).unwrap(),
            "first"
        );
        tui.copy_text("second".into(), "second copied".into());
        assert!(entries.try_recv().is_err(), "copies must be serialized");
        tui.act(Action::Insert('x'), &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "x");
        release.send(()).unwrap();
        assert_eq!(
            entries.recv_timeout(Duration::from_secs(1)).unwrap(),
            "second"
        );
        release.send(()).unwrap();
        let one = events.blocking_recv().unwrap();
        let two = events.blocking_recv().unwrap();
        assert!(matches!(one,Wake::Copied {message,..} if message=="first copied"));
        assert!(matches!(two,Wake::Copied {message,..} if message=="second copied"));
    }
    #[test]
    fn manual_scrolling_stops_an_unreleased_edge_drag_but_keeps_the_selection() {
        for action in [
            Action::Scroll(-1),
            Action::Scroll(1),
            Action::Scroll(0),
            Action::PageScroll(-1),
            Action::PageScroll(1),
            Action::ScrollToBottom,
        ] {
            let (host, tui) = assemble(crate::surface::Headless::new(80, 24));
            host.modules
                .add_producer(crate::modules::transcript::Transcript::new())
                .unwrap();
            host.absorb(&atomcode_kernel::session::SessionEvent::AssistantMessage {
                turn: 1,
                round: 0,
                text: (0..200)
                    .map(|i| format!("line {i}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                reasoning_blocks: Vec::new(),
                meta: None,
            });
            host.moment.write().unwrap().scroll = crate::moment::ScrollPos(20);
            host.compose((80, 24));
            let rect = {
                let m = host.moment.read().unwrap();
                host.block_view((80, 24), &m).unwrap().rect
            };
            tui.act(Action::SelectFrom(rect.x + 2, rect.y + 2), &tui.client);
            tui.act(Action::SelectTo(rect.x + 2, rect.y), &tui.client);
            let selected = {
                let m = host.moment.read().unwrap();
                assert!(
                    m.edge_scroll.is_some(),
                    "dragging at the edge arms automatic scrolling"
                );
                m.stream_selection
            };
            // No release arrives. The wheel / page key still takes precedence.
            tui.act(action.clone(), &tui.client);
            {
                let m = host.moment.read().unwrap();
                assert!(
                    m.edge_scroll.is_none(),
                    "{action:?} must stop the edge timer"
                );
                assert_eq!(
                    m.stream_selection, selected,
                    "{action:?} keeps the selected text"
                );
                assert!(m.selection.is_some());
            }
            // A fresh real drag can resume edge scrolling.
            tui.act(Action::SelectTo(rect.x + 2, rect.y), &tui.client);
            assert!(host.moment.read().unwrap().edge_scroll.is_some());
        }
    }

    #[test]
    fn scrollbar_click_and_drag_move_history_without_starting_a_selection() {
        let (host, tui) = assemble(crate::surface::Headless::new(80, 24));
        host.modules
            .add_producer(crate::modules::transcript::Transcript::new())
            .unwrap();
        host.absorb(&atomcode_kernel::session::SessionEvent::AssistantMessage {
            turn: 1,
            round: 0,
            text: (0..200)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        });
        let idle = host.compose((80, 24));
        assert!(
            idle.part("conversation-scrollbar").is_none(),
            "auto hides the idle bottom scrollbar"
        );
        host.moment.write().unwrap().scrollbar_mode = crate::moment::ScrollbarMode::Always;
        let frame = host.compose((80, 24));
        assert_eq!(
            idle.part("stream").unwrap().rect,
            frame.part("stream").unwrap().rect
        );
        assert_eq!(
            idle.part("stream").unwrap().lines,
            frame.part("stream").unwrap().lines
        );
        let track = frame.part("conversation-scrollbar").unwrap().rect;
        assert!(tui.scrollbar_input(crate::surface::Click::Press, track.x, track.y));
        assert!(host.moment.read().unwrap().scroll.0 > 0);
        assert!(host.moment.read().unwrap().selection.is_none());
        assert!(tui.scrollbar_input(crate::surface::Click::Drag, track.x - 3, track.bottom()));
        assert_eq!(host.moment.read().unwrap().scroll.0, 0);
        assert!(tui.scrollbar_input(crate::surface::Click::Release, track.x, track.bottom()));
        assert!(tui.scroll_drag.lock().unwrap().is_none());
        assert!(!host.moment.read().unwrap().scrollbar_dragging);
        host.moment.write().unwrap().scrollbar_mode = crate::moment::ScrollbarMode::Hidden;
        assert!(host
            .compose((80, 24))
            .part("conversation-scrollbar")
            .is_none());
        assert!(host.scrollbar_at(track.x, track.y).is_none());
        host.moment.write().unwrap().scrollbar_dragging = true;
        assert!(!tui.scrollbar_input(crate::surface::Click::Press, track.x, track.y));
        assert!(!host.moment.read().unwrap().scrollbar_dragging);
    }
}

fn memory_tabs(output: &str) -> Option<Vec<crate::sheet::DocTab>> {
    use crate::i18n::product::{t, Msg};
    use atomcode_capabilities::memory::store::MemorySection;
    let sections: Vec<MemorySection> = serde_json::from_str(output).ok()?;
    let review = sections
        .iter()
        .find_map(|section| section.review.as_ref())
        .cloned();
    let mut tabs: Vec<_> = sections
        .into_iter()
        .map(|section| {
            let label = match section.scope.as_str() {
                "project" => Msg::StatusMemoryScopeProject,
                "global" => Msg::StatusMemoryScopeGlobal,
                "local" => Msg::StatusMemoryScopeLocal,
                _ => return None,
            };
            let mut body = if section.text.trim().is_empty() {
                crate::i18n::t(crate::i18n::Msg::MemoryEmpty).into_owned()
            } else {
                section.text
            };
            if !section.entries.is_empty() {
                let catalog: String = section
                    .entries
                    .iter()
                    .map(|entry| entry.describe())
                    .collect();
                body = format!(
                    "### {}\n\n{catalog}\n---\n\n### {}\n\n{body}",
                    t(Msg::MemoryEntryCatalog),
                    t(Msg::MemoryOriginalSource)
                );
            }
            Some(crate::sheet::DocTab::new(
                t(label),
                format!("## {}\n\n{body}", section.path.display()),
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    if let Some(review) = review {
        tabs.insert(
            0,
            crate::sheet::DocTab::new(t(Msg::StatusMemoryInjection), review),
        );
    }
    Some(tabs)
}

#[cfg(test)]
mod memory_tab_tests {
    use super::*;
    #[test]
    fn memory_review_is_separate_from_unmodified_source_tabs() {
        let tabs = memory_tabs(r##"[{"scope":"project","path":"/project/memory.md","text":"- original","review":"# Memory status\nWARNING: omitted"}]"##).unwrap();
        assert_eq!(tabs.len(), 2);
        assert!(tabs[1].markdown.contains("- original"));
        assert!(!tabs[1].markdown.contains("WARNING"));
        assert!(tabs[0].markdown.contains("WARNING: omitted"));
    }
    #[test]
    fn every_source_entry_has_a_visible_id_even_without_a_prompt_candidate() {
        let entry = atomcode_capabilities::memory::entry::MemoryEntry::legacy("OLD_FACT");
        let id = entry.metadata.id.clone();
        let output = serde_json::json!([{"scope":"project","path":"/project/memory.md","text":"# notes\n- OLD_FACT\n","entries":[entry]}]).to_string();
        let tabs = memory_tabs(&output).unwrap();
        assert!(tabs[0].markdown.contains(&id));
        assert!(
            tabs[0].markdown.contains("# notes\n- OLD_FACT"),
            "original source remains available"
        );
    }
    #[test]
    fn memory_sources_have_separate_tabs_even_when_empty() {
        let _locale = crate::i18n::test_lock();
        let tabs = memory_tabs(r#"[{"scope":"project","path":"/project/memory.md","text":"PROJECT\n[Global]\n## heading"},{"scope":"global","path":"/global/memory.md","text":"GLOBAL"},{"scope":"local","path":"/local/memory.md","text":""}]"#).unwrap();
        assert_eq!(tabs.len(), 3);
        assert!(tabs[0].markdown.contains("PROJECT\n[Global]\n## heading"));
        assert!(!tabs[0].markdown.contains("GLOBAL"));
        assert!(tabs[1].markdown.contains("GLOBAL"));
        assert!(tabs[2].markdown.contains("/local/memory.md"));
        let mut doc = crate::sheet::Doc::new("memory", Vec::new(), tabs);
        doc.top = 20;
        assert!(doc.show(1));
        assert_eq!(doc.top, 0);
        doc.top = 5;
        assert!(doc.show(0));
        assert_eq!(doc.top, 20);
        assert!(doc.show(1));
        assert_eq!(doc.top, 5);
    }
}

#[cfg(test)]
mod newline_settings_tests {
    use super::*;
    use crate::settings::{Applies, SettingKind, SettingRow, Settings, SettingsView, NEWLINE_KEYS};
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};

    struct Port(Mutex<String>);
    struct DiffPort(Mutex<bool>);
    impl Settings for DiffPort {
        fn rows(&self) -> SettingsView {
            SettingsView::new(vec![SettingRow {
                id: "ui.wrap_diff".into(),
                label: "Wrap diff".into(),
                value: self.0.lock().unwrap().to_string(),
                kind: SettingKind::Boolean,
                applies: Applies::Immediately,
            }])
        }
        fn set(&self, _: &str, value: &str) -> Result<SettingsView, String> {
            *self.0.lock().unwrap() = value.parse().map_err(|_| "invalid boolean")?;
            Ok(self.rows())
        }
        fn reset(&self, id: &str) -> Result<SettingsView, String> {
            self.set(id, "true")
        }
    }

    #[test]
    fn settings_reflow_an_open_diff_without_rebuilding_the_runtime() {
        let (host, tui) = assemble(crate::surface::Headless::new(30, 24));
        host.modules
            .add_view(Arc::new(crate::module::Mounted::<
                crate::modules::sheet::SheetView,
            >::new()))
            .unwrap();
        assert!(
            host.open_sheet(crate::sheet::Sheet::read(crate::sheet::Read::diff(
                "diff",
                "a",
                "@@ -0,0 +1 @@\n+longlonglonglonglonglonglonglonglonglonglonglong",
            )))
        );
        let port = Arc::new(DiffPort(Mutex::new(false)));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        let _ = app.context().provide::<SettingsSvc>(port).unwrap();
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.refresh_settings();
        {
            let moment = host.moment.read().unwrap();
            assert!(moment.clip_diff);
            let crate::sheet::Page::Read(read) = &moment.sheet.as_ref().unwrap().page else {
                unreachable!()
            };
            assert!(!read.wrap_diff);
        }
        tui.apply_setting("ui.wrap_diff", "true").unwrap();
        // The settings panel refreshes its projection after a successful edit.
        tui.refresh_settings();
        let moment = host.moment.read().unwrap();
        assert!(!moment.clip_diff);
        let crate::sheet::Page::Read(read) = &moment.sheet.as_ref().unwrap().page else {
            unreachable!()
        };
        assert!(read.wrap_diff);
        assert!(read.display_len(20) > 1);
    }
    impl Settings for Port {
        fn rows(&self) -> SettingsView {
            SettingsView::new(vec![SettingRow {
                id: NEWLINE_KEYS.into(),
                label: "Newline".into(),
                value: self.0.lock().unwrap().clone(),
                kind: SettingKind::Text,
                applies: Applies::Immediately,
            }])
        }
        fn set(&self, _: &str, value: &str) -> Result<SettingsView, String> {
            *self.0.lock().unwrap() = value.into();
            Ok(self.rows())
        }
        fn reset(&self, id: &str) -> Result<SettingsView, String> {
            self.set(id, "default")
        }
    }

    #[test]
    fn settings_apply_newline_without_rebuilding_the_runtime() {
        let (_, tui) = assemble(crate::surface::Headless::new(80, 24));
        tui.keys.add(&crate::keymap::Default_).unwrap();
        let port = Arc::new(Port(Mutex::new("default".into())));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        let _ = app.context().provide::<SettingsSvc>(port.clone()).unwrap();
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.refresh_settings();
        tui.apply_setting(NEWLINE_KEYS, "alt+j").unwrap();
        assert_eq!(tui.keys.newline_names(), vec!["alt+j"]);
        assert!(tui.apply_setting(NEWLINE_KEYS, "enter").is_err());
        assert_eq!(*port.0.lock().unwrap(), "alt+j");
        assert_eq!(tui.keys.newline_names(), vec!["alt+j"]);
        // A hand edit must not replace a usable map with a conflicting one.
        *port.0.lock().unwrap() = "ctrl+c".into();
        tui.refresh_settings();
        assert_eq!(tui.keys.newline_names(), vec!["alt+j"]);
        tui.reset_setting(NEWLINE_KEYS).unwrap();
        assert!(tui.keys.newline_names().contains(&"ctrl+j".into()));
    }
}

#[cfg(test)]
mod session_mention_tests {
    fn dismiss_mention(tui: &super::Tui, input: &str, caret: usize) {
        {
            let mut moment = tui.host.moment.write().unwrap();
            moment.input = input.into();
            moment.caret = caret;
        }
        tui.refresh_menu();
        assert!(tui.host.menu_open());
        tui.slash_menu_key(
            crate::surface::KeyPress::new(crate::surface::Key::Esc, crate::surface::Mods::NONE),
            &tui.client,
        );
        assert!(!tui.host.menu_open());
    }

    #[test]
    fn editing_inside_a_dismissed_mention_keeps_the_menu_closed() {
        use super::Action;

        let (host, tui) = super::assemble(crate::surface::Headless::new(80, 24));
        dismiss_mention(&tui, "@src", "@sr".len());
        tui.act(Action::Insert('中'), &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "@sr中c");
        assert!(!host.menu_open());
        tui.act(Action::DeleteForward, &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "@sr中");
        assert!(!host.menu_open());
        tui.act(Action::Backspace, &tui.client);
        assert_eq!(host.moment.read().unwrap().input, "@sr");
        assert!(!host.menu_open());
    }

    #[test]
    fn a_line_break_expires_the_dismissal_before_backspace() {
        use super::Action;

        for (input, newline) in [("@src", Action::Newline), ("@src\\", Action::Submit)] {
            let (host, tui) = super::assemble(crate::surface::Headless::new(80, 24));
            dismiss_mention(&tui, input, input.len());
            tui.act(newline, &tui.client);
            assert_eq!(host.moment.read().unwrap().input, "@src\n");
            assert!(!host.menu_open());
            tui.act(Action::Backspace, &tui.client);
            assert_eq!(host.moment.read().unwrap().input, "@src");
            assert!(host.menu_open());
        }
    }

    #[test]
    fn moving_to_another_input_row_expires_the_dismissal() {
        use super::Action;

        let (host, tui) = super::assemble(crate::surface::Headless::new(80, 24));
        dismiss_mention(&tui, "@src\nnotes", "@src".len());
        tui.act(Action::CaretDown, &tui.client);
        assert!(!host.menu_open());
        tui.act(Action::CaretUp, &tui.client);
        assert_eq!(host.moment.read().unwrap().caret, "@src".len());
        assert!(host.menu_open());
    }

    #[test]
    fn picking_a_session_keeps_surrounding_text_and_closes_completion() {
        let mut moment = crate::moment::Moment::default();
        moment.input = "compare @old suffix".into();
        moment.caret = "compare @o".len();
        let reference = atomcode_capabilities::session::reference::SessionReference {
            bucket: "0123456789abcdef".into(),
            id: "stable-id".into(),
        }
        .spelling("会话 同名");
        assert!(super::put_path(&mut moment, &reference));
        assert_eq!(moment.input, format!("compare {reference}  suffix"));
        assert!(
            atomcode_capabilities::file_index::detect_at_mention(&moment.input, moment.caret)
                .is_none()
        );
        assert_eq!(
            atomcode_capabilities::session::reference::parse(&moment.input).unwrap()[0].id,
            "stable-id"
        );
    }
    #[test]
    fn real_file_names_cannot_activate_an_internal_category() {
        let (host, tui) = super::assemble(crate::surface::Headless::new(80, 24));
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "read @atom".into();
            moment.caret = moment.input.len();
        }
        tui.complete_path("@atomcode-filter:files");
        assert_eq!(
            host.moment.read().unwrap().input,
            "read @atomcode-filter:files "
        );
        assert_eq!(*tui.mention_kind.lock().unwrap(), 0);
        tui.complete_path("@\0mention-filter:sessions");
        assert_eq!(*tui.mention_kind.lock().unwrap(), 2);
        tui.complete_path("@\0mention-filter:workspace");
        assert_eq!(*tui.mention_kind.lock().unwrap(), 3);
    }

    /// Esc on an `@` token declines it: the mention menu stays closed while
    /// the caret stays on the token — even as more of the token is typed —
    /// and the decline clears once the caret leaves the token.
    #[test]
    fn an_escaped_at_token_keeps_the_menu_closed_until_the_caret_leaves() {
        let (host, tui) = super::assemble(crate::surface::Headless::new(80, 24));
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "@atomcode notes".into();
            moment.caret = "@atomcode".len();
        }
        tui.refresh_menu();
        assert!(host.menu_open(), "the mention menu is up");

        // Esc through the real key path: the token at the caret is declined.
        tui.slash_menu_key(
            crate::surface::KeyPress::new(crate::surface::Key::Esc, crate::surface::Mods::NONE),
            &tui.client,
        );
        tui.refresh_menu();
        assert!(
            !host.menu_open(),
            "an explicitly declined token does not reopen the menu"
        );

        // Typing more of the token keeps it declined — and so does backspacing
        // it shorter: it is still the same token the caret sits on.
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "@atomcode-notes".into();
            moment.caret = moment.input.len();
        }
        tui.refresh_menu();
        assert!(!host.menu_open(), "still the declined token");
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "@atomcode".into();
            moment.caret = moment.input.len();
        }
        tui.refresh_menu();
        assert!(
            !host.menu_open(),
            "backspacing the same token stays declined"
        );

        // The caret leaves the token: the decline is stale and the next `@`
        // may ask again.
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "说 @atomcode-notes".into();
            moment.caret = moment.input.len();
        }
        tui.refresh_menu();
        assert!(
            host.menu_open(),
            "a new token at a different position asks again"
        );
        assert!(
            tui.mention_declined.lock().unwrap().is_none(),
            "the stale decline record expires once the caret leaves the token"
        );

        // And back on the first token the decline is stale too: it was
        // cleared the moment the caret moved to a different token.
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "@atomcode-notes".into();
            moment.caret = "@atomcode".len();
        }
        tui.refresh_menu();
        assert!(
            host.menu_open(),
            "the caret returned to the old token: the stale decline must not suppress it"
        );

        // Esc again, then REPLACE the token's text at the same offset: a new
        // token that is not an extension of the dismissed one must ask again.
        tui.slash_menu_key(
            crate::surface::KeyPress::new(crate::surface::Key::Esc, crate::surface::Mods::NONE),
            &tui.client,
        );
        tui.refresh_menu();
        assert!(!host.menu_open(), "the re-declined token is suppressed");
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "@完全不同 into".into();
            moment.caret = "@完全不同".len();
        }
        tui.refresh_menu();
        assert!(
            host.menu_open(),
            "a replaced token at the same offset is not the dismissed one"
        );
    }

    /// Entering reverse search / history browsing must not wipe the decline:
    /// the input is untouched while browsing, so the record has not gone
    /// stale — and when browsing ends on the same token, the menu stays away.
    #[test]
    fn browsing_leaves_the_declined_token_alone() {
        use atomcode_capabilities::file_index::Entry;

        let (host, tui) = super::assemble(crate::surface::Headless::new(100, 24));
        let cwd = std::path::PathBuf::from("workspace");
        {
            let mut moment = host.moment.write().unwrap();
            moment.cwd = cwd.to_string_lossy().into_owned();
            moment.input = "@atomcode notes".into();
            moment.caret = "@atomcode".len();
        }
        *tui.files.lock().unwrap() = Some((
            cwd.clone(),
            super::FileIndex::from_entries(
                cwd,
                vec![Entry {
                    rel_path: "atomcode.rs".into(),
                    is_dir: false,
                    depth: 1,
                }],
            ),
        ));
        tui.refresh_menu();
        assert_eq!(host.menu_selected().as_deref(), Some("@atomcode.rs"));
        tui.decline_current_mention();
        tui.refresh_menu();
        assert!(!host.menu_open(), "the declined token holds the menu down");

        // Browsing starts: the menu is suppressed while it lasts, and the
        // record must survive it — observable once browsing ends.
        {
            let mut moment = host.moment.write().unwrap();
            moment.history_at = Some(1);
        }
        tui.refresh_menu();
        assert!(
            !host.menu_open(),
            "browsing shows no mention menu while it lasts"
        );

        // Browsing ends on the same token: the decline still holds.
        {
            let mut moment = host.moment.write().unwrap();
            moment.history_at = None;
        }
        tui.refresh_menu();
        assert!(
            !host.menu_open(),
            "browsing must not wipe the decline: the same token stays declined"
        );
    }

    /// The double-Esc that clears the line drops the declined token's record
    /// with it: the line is gone, so a fresh token on the cleared line asks
    /// again instead of inheriting a decline keyed to a token that no longer
    /// exists.
    #[test]
    fn a_double_esc_that_clears_the_line_drops_the_decline_record() {
        let (host, tui) = super::assemble(crate::surface::Headless::new(80, 24));
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "@atomcode notes".into();
            moment.caret = "@atomcode".len();
        }
        tui.refresh_menu();
        assert!(host.menu_open(), "the mention menu is up");

        // First Esc declines the token through the menu path.
        tui.slash_menu_key(
            crate::surface::KeyPress::new(crate::surface::Key::Esc, crate::surface::Mods::NONE),
            &tui.client,
        );
        tui.refresh_menu();
        assert!(!host.menu_open(), "the declined token holds the menu down");
        assert!(tui.mention_declined.lock().unwrap().is_some());

        // The next two Esc presses reach the composer. The first arms the
        // double tap, and the second clears the line and the decline record.
        tui.act(crate::keymap::Action::Escape, &tui.client);
        tui.act(crate::keymap::Action::Escape, &tui.client);
        {
            let moment = host.moment.read().unwrap();
            assert!(moment.input.is_empty(), "the line is cleared");
        }
        assert!(
            tui.mention_declined.lock().unwrap().is_none(),
            "the decline record goes with the line"
        );

        // A fresh token on the cleared line asks again.
        {
            let mut moment = host.moment.write().unwrap();
            moment.input = "@atomcode notes".into();
            moment.caret = "@atomcode".len();
        }
        tui.refresh_menu();
        assert!(
            host.menu_open(),
            "a fresh token on the cleared line asks again"
        );
    }

    #[test]
    fn preview_labels_and_workspace_filters_keep_their_reference_identity() {
        use atomcode_capabilities::session::{
            reference, SessionManager, SessionMeta, StorageOwner,
        };
        use atomcode_kernel::session::{LoggedEvent, SessionEvent, SessionHeader};

        let root = tempfile::tempdir().unwrap();
        let local = "0123456789abcdef";
        let other = "fedcba9876543210";
        for (bucket, cwd, prompt) in [
            (local, "/local", "  Local\n  question  "),
            (other, "/another", "Other question"),
        ] {
            let manager = SessionManager::with_root(root.path().join(bucket));
            let lease = manager.acquire_lease("same-id").unwrap();
            let mut meta = SessionMeta::new("same-id", cwd, 1);
            meta.owner = StorageOwner::Native;
            manager
                .create_event_session(&lease, &SessionHeader::new("same-id"), &meta)
                .unwrap();
            manager
                .append_events(
                    &lease,
                    &[
                        LoggedEvent {
                            seq: 1,
                            at: 1,
                            event: SessionEvent::TurnStart { turn: 1 },
                        },
                        LoggedEvent {
                            seq: 2,
                            at: 2,
                            event: SessionEvent::UserMessage {
                                turn: 1,
                                text: prompt.into(),
                                images: Vec::new(),
                            },
                        },
                    ],
                )
                .unwrap();
        }

        let (_, tui) = super::assemble(crate::surface::Headless::new(80, 24));
        {
            let mut cache = tui.session_references.lock().unwrap();
            cache.entries = super::SessionSuggestion::scan(root.path());
            cache.checked = Some(std::time::Instant::now());
        }
        *tui.mention_kind.lock().unwrap() = 2;
        let rows = tui.mention_rows("/local", "same-id");
        assert_eq!(rows.len(), 2);
        for (row, label, bucket) in [
            (&rows[0], "Local question", local),
            (&rows[1], "Other question", other),
        ] {
            assert_eq!(row.label, label);
            assert_eq!(
                reference::parse(&row.value).unwrap(),
                vec![reference::SessionReference {
                    bucket: bucket.into(),
                    id: "same-id".into(),
                }]
            );
        }
        assert_eq!(
            tui.mention_rows("/local", "other question"),
            vec![rows[1].clone()]
        );
        *tui.mention_kind.lock().unwrap() = 3;
        assert_eq!(tui.mention_rows("/local", "same-id"), vec![rows[0].clone()]);
    }
}

#[cfg(test)]
mod tool_generation_tests {
    use super::*;
    #[test]
    fn tool_observations_refresh_only_the_leads_active_generation() {
        let (host, tui) = assemble(crate::surface::Headless::new(80, 24));
        {
            let mut view = tui.client.view.lock().unwrap();
            view.root = "lead".into();
            view.on_screen = "lead".into();
        }
        {
            let mut moment = host.moment.write().unwrap();
            moment.generation.absorb(
                &atomcode_kernel::session::SessionEvent::RequestHeader {
                    turn: 1,
                    round: 1,
                    model: "m".into(),
                    reason: atomcode_kernel::session::HeaderReason::Append,
                },
                crate::moment::Timestamp::millis(0),
            );
            moment.now = crate::moment::Timestamp::millis(60_000);
        }
        let fragment = || AgentEvent::ToolCallStreaming {
            index: 0,
            id: Some("call".into()),
            name: Some("read_file".into()),
            arguments: "{}".into(),
        };
        assert!(tui.on_event(fragment()));
        assert_eq!(
            host.moment.read().unwrap().quiet_since,
            Some(crate::moment::Timestamp::millis(60_000))
        );
        let before = host.moment.read().unwrap().generation.clone();
        tui.client.view.lock().unwrap().on_screen = "member".into();
        assert!(!tui.on_event(fragment()));
        assert_eq!(host.moment.read().unwrap().generation, before);
    }
}

#[cfg(test)]
mod command_transport_tests {
    use super::*;
    struct NoopHost;
    #[async_trait]
    impl HostControl for NoopHost {
        async fn call(&self, _: HostCommand) -> Result<HostReply, atomcode_host_api::HostError> {
            Ok(HostReply::Done)
        }
        fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
            mpsc::unbounded_channel().1
        }
    }
    async fn policy_command(
        rx: &mut mpsc::UnboundedReceiver<AgentCommand>,
        expected: &str,
    ) -> CommandId {
        let AgentCommand::Invoke { id, name, args, .. } = rx.recv().await.unwrap() else {
            panic!("expected policy command");
        };
        assert_eq!(name, "policy");
        assert_eq!(args, expected);
        id
    }

    #[tokio::test]
    async fn policy_seven_reads_keep_one_copy_and_a_working_choice() {
        use atomcode_kernel::event::PolicyIntervention;
        let (host, tui) = assemble(Headless::new(100, 24));
        let (tx, mut rx) = mpsc::unbounded_channel();
        tui.client.connect(tx, Arc::new(NoopHost));
        let before = host.stream.read().unwrap().len();
        let intervention = PolicyIntervention::credential_shell_blocked();
        tui.on_event(AgentEvent::PolicyIntervention {
            intervention: intervention.clone(),
        });
        let output = pt(PMsg::PolicyRecoverySafeInstructions).into_owned();
        for n in 0..7 {
            host.asks.take().unwrap().answer(Some("how".into()));
            let id = policy_command(&mut rx, "how").await;
            assert!(tui.on_event(AgentEvent::Invoked {
                id,
                output: output.clone(),
                queued: false,
                failed: Some(false)
            }));
            assert_eq!(host.stream.read().unwrap().len(), before + 1);
            let question = host.asks.current().unwrap().question;
            assert_eq!(question.options, policy_options(&intervention));
            assert_eq!(question.prompt == output, n > 0);
        }
        host.asks.take().unwrap().answer(Some("done".into()));
        let id = policy_command(&mut rx, "done").await;
        tui.on_event(AgentEvent::Invoked {
            id,
            output: "ok".into(),
            queued: false,
            failed: Some(false),
        });
        assert!(!host.asks.is_waiting());
        assert!(tui
            .client
            .view
            .lock()
            .unwrap()
            .screen()
            .unwrap()
            .policy_panel
            .is_none());
    }

    #[tokio::test]
    async fn a_hint_is_drawn_and_a_warning_is_left_to_the_log() {
        let (host, tui) = assemble(Headless::new(100, 24));
        let before = host.stream.read().unwrap().len();
        assert!(!tui.on_event(AgentEvent::Warning("said by the log".into())));
        assert_eq!(host.stream.read().unwrap().len(), before);
        assert!(tui.on_event(AgentEvent::Hint("came back heavy".into())));
        assert_eq!(host.stream.read().unwrap().len(), before + 1);
    }

    #[tokio::test]
    async fn policy_late_read_cannot_replace_the_next_question() {
        use atomcode_kernel::event::{PolicyIntervention, PolicyRecoveryAction};
        let (host, tui) = assemble(Headless::new(100, 24));
        let (tx, mut rx) = mpsc::unbounded_channel();
        tui.client.connect(tx, Arc::new(NoopHost));
        tui.on_event(AgentEvent::PolicyIntervention {
            intervention: PolicyIntervention::credential_shell_blocked(),
        });
        host.asks.take().unwrap().answer(None);
        tui.client.invoke("policy", "how");
        let id = policy_command(&mut rx, "how").await;
        let next = PolicyIntervention {
            actions: vec![PolicyRecoveryAction::EndTask],
            ..PolicyIntervention::credential_shell_blocked()
        };
        tui.on_event(AgentEvent::PolicyIntervention {
            intervention: next.clone(),
        });
        let before = host.stream.read().unwrap().len();
        tui.on_event(AgentEvent::Invoked {
            id,
            output: "stale".into(),
            queued: false,
            failed: Some(false),
        });
        assert_eq!(host.stream.read().unwrap().len(), before);
        assert_eq!(
            host.asks.current().unwrap().question.options,
            policy_options(&next)
        );
        host.asks.take().unwrap().answer(None);
        assert!(!host.asks.is_waiting());
    }

    #[tokio::test]
    async fn policy_failed_read_does_not_consume_the_first_copy() {
        use atomcode_kernel::event::PolicyIntervention;
        let (host, tui) = assemble(Headless::new(100, 24));
        let (tx, mut rx) = mpsc::unbounded_channel();
        tui.client.connect(tx, Arc::new(NoopHost));
        let before = host.stream.read().unwrap().len();
        for (n, failed) in [true, false, false].into_iter().enumerate() {
            tui.on_event(AgentEvent::PolicyIntervention {
                intervention: PolicyIntervention::credential_shell_blocked(),
            });
            host.asks.take().unwrap().answer(None);
            assert!(!host.asks.is_waiting());
            tui.client.invoke("policy", "how");
            let id = policy_command(&mut rx, "how").await;
            tui.on_event(AgentEvent::Invoked {
                id,
                output: if failed {
                    "refused".into()
                } else {
                    "instructions".into()
                },
                queued: false,
                failed: Some(failed),
            });
            assert_eq!(host.asks.is_waiting(), !failed);
            assert_eq!(host.stream.read().unwrap().len(), before + (n + 1).min(2));
        }
    }

    #[tokio::test]
    async fn policy_reply_does_not_follow_a_session_switch() {
        use atomcode_kernel::event::PolicyIntervention;
        let (host, tui) = assemble(Headless::new(100, 24));
        let (tx, mut rx) = mpsc::unbounded_channel();
        tui.client.connect(tx, Arc::new(NoopHost));
        tui.on_event(AgentEvent::PolicyIntervention {
            intervention: PolicyIntervention::credential_shell_blocked(),
        });
        host.asks.take().unwrap().answer(Some("how".into()));
        let id = policy_command(&mut rx, "how").await;
        tui.client.follow_switched("new-session");
        let before = host.stream.read().unwrap().len();
        tui.on_event(AgentEvent::Invoked {
            id,
            output: "previous session".into(),
            queued: false,
            failed: Some(false),
        });
        assert_eq!(host.stream.read().unwrap().len(), before);
        assert!(!host.asks.is_waiting());
    }

    #[test]
    fn only_memory_listings_request_json_and_open_the_viewer() {
        for (args, listing, expected) in [
            ("", true, "--json "),
            (
                "list --topic architecture",
                true,
                "--json list --topic architecture",
            ),
            ("list --json", true, "list --json"),
            (
                "update m-example replacement",
                false,
                "update m-example replacement",
            ),
            ("pin m-example", false, "pin m-example"),
            ("deprecate m-example", false, "deprecate m-example"),
            ("--unknown", false, "--unknown"),
        ] {
            let client = AgentClient::default();
            let (sender, mut receiver) = mpsc::unbounded_channel();
            client.connect(sender, Arc::new(NoopHost));
            client.invoke("memory", args);
            let AgentCommand::Invoke { args: actual, .. } = receiver.try_recv().unwrap() else {
                panic!("expected command invocation");
            };
            assert_eq!(actual, expected);
            assert_eq!(
                !client.view.lock().unwrap().memory_invocations.is_empty(),
                listing
            );
        }
    }
}

#[cfg(test)]
mod switched_replay_tests {
    use super::*;
    #[test]
    fn only_the_current_subscription_receipt_finishes_replay() {
        let client = AgentClient::default();
        client.follow_switched("first");
        let first = client.view.lock().unwrap().replay_receipt.clone().unwrap();
        client.follow_switched("second");
        let second = client.view.lock().unwrap().replay_receipt.clone().unwrap();
        assert!(!client.finish_replay(&first));
        assert!(client.replaying());
        assert!(client.finish_replay(&second));
        assert!(!client.replaying());
    }
    #[test]
    fn a_rejected_subscription_releases_the_frame_and_old_facts_stay_out() {
        let (host, tui) = assemble(crate::surface::Headless::new(80, 24));
        tui.client.follow_switched("current");
        let receipt = tui
            .client
            .view
            .lock()
            .unwrap()
            .replay_receipt
            .clone()
            .unwrap();
        assert!(tui.on_event(AgentEvent::Rejected {
            command: receipt,
            error: atomcode_kernel::event::CommandError::Unavailable
        }));
        assert!(!tui.client.replaying());
        assert!(host.moment.read().unwrap().scroll.is_at_bottom());
        assert!(!tui.client.keep(&Committed {
            session: "old".into(),
            seq: 1,
            at: 0,
            event: atomcode_kernel::session::SessionEvent::TurnStart { turn: 1 }
        }));
    }
}

#[cfg(test)]
mod allowance_switch_tests {
    use super::*;
    use crate::surface::Headless;
    use atomcode_kernel::agent::AgentDescription;
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};

    struct Meter {
        requests: mpsc::UnboundedSender<tokio::sync::oneshot::Sender<HostReply>>,
    }
    #[async_trait]
    impl HostControl for Meter {
        async fn call(
            &self,
            command: HostCommand,
        ) -> Result<HostReply, atomcode_host_api::HostError> {
            if matches!(command, HostCommand::Usage { .. }) {
                let (send, receive) = tokio::sync::oneshot::channel();
                self.requests.send(send).unwrap();
                return Ok(receive.await.unwrap());
            }
            Ok(HostReply::Done)
        }
        fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
            mpsc::unbounded_channel().1
        }
    }
    fn reply(windows: Vec<atomcode_host_api::UsageWindow>) -> HostReply {
        HostReply::Usage {
            unavailable: None,
            stats_unavailable: None,
            plan: None,
            stats: None,
            windows,
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_successful_turn_rechecks_spent_quota_before_the_throttle_expires() {
        use atomcode_kernel::event::StopReason;

        let (host, tui) = assemble(Headless::new(100, 24));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.client.follow("lead");
        let (commands, _received) = mpsc::unbounded_channel();
        let (requests, mut pending) = mpsc::unbounded_channel();
        tui.client.connect(commands, Arc::new(Meter { requests }));
        let spent = atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: true,
            resets_at: "14:17".into(),
            resets_in_seconds: 12_360,
            window_seconds: 18_000,
            used_percent: Some(100),
            calls_used: None,
            call_limit: None,
        };
        {
            let mut moment = host.moment.write().unwrap();
            moment.allowance =
                crate::moment::Allowance::nearest(std::slice::from_ref(&spent), moment.now);
        }
        tui.on_event(AgentEvent::TurnComplete {
            provider_failure: None,
            turn: Some(1),
            reason: StopReason::RateLimited,
        });
        let old = pending.recv().await.unwrap();
        let success = |turn| AgentEvent::TurnComplete {
            provider_failure: None,
            turn: Some(turn),
            reason: StopReason::Stopped,
        };
        tui.on_event(success(2));
        tokio::task::yield_now().await;
        let refreshed = pending
            .try_recv()
            .expect("a successful turn checks immediately");
        tui.on_event(success(3));
        tokio::task::yield_now().await;
        assert!(
            pending.try_recv().is_err(),
            "the forced refresh is coalesced"
        );

        refreshed
            .send(reply(vec![atomcode_host_api::UsageWindow {
                exhausted: false,
                used_percent: Some(0),
                ..spent.clone()
            }]))
            .unwrap();
        tokio::task::yield_now().await;
        old.send(reply(vec![spent])).unwrap();
        tokio::task::yield_now().await;
        let allowance = host.moment.read().unwrap().allowance.clone().unwrap();
        assert_eq!(
            allowance.percent, 0,
            "the old 100% reply cannot restore the badge"
        );
        assert!(!tui.allowance_nudged.load(Ordering::SeqCst));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn the_idle_beat_reasks_a_visible_badge_and_stays_throttled() {
        let (host, tui) = assemble(Headless::new(100, 24));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.client.follow("lead");
        let (commands, _received) = mpsc::unbounded_channel();
        let (requests, mut pending) = mpsc::unbounded_channel();
        tui.client.connect(commands, Arc::new(Meter { requests }));
        let windows = vec![atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: false,
            resets_at: "17:51".into(),
            resets_in_seconds: 100,
            window_seconds: 18_000,
            used_percent: Some(99),
            calls_used: None,
            call_limit: None,
        }];
        {
            let mut m = host.moment.write().unwrap();
            m.allowance = crate::moment::Allowance::nearest(&windows, m.now);
        }
        // The badge is on the row: the idle beat re-asks.
        tui.idle_beat();
        let answer = pending.recv().await.unwrap();
        answer.send(reply(windows.clone())).unwrap();
        tokio::task::yield_now().await;
        // The throttle holds: a second idle beat right after does not ask.
        tui.idle_beat();
        tokio::task::yield_now().await;
        assert!(
            pending.try_recv().is_err(),
            "the idle re-ask must be held to ALLOWANCE_EVERY"
        );
        // The throttle expires: the same visible badge asks again — proof
        // the clock has left the throttle window.
        tokio::time::advance(ALLOWANCE_EVERY).await;
        tui.idle_beat();
        let later = pending.recv().await.unwrap();
        // A REFRESHED figure, not the one the row already shows: the point of
        // the idle re-ask is that the badge follows it.
        let refreshed = vec![atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: false,
            resets_at: "17:51".into(),
            resets_in_seconds: 100,
            window_seconds: 18_000,
            used_percent: Some(90),
            calls_used: None,
            call_limit: None,
        }];
        later.send(reply(refreshed.clone())).unwrap();
        tokio::task::yield_now().await;
        assert!(
            host.moment
                .read()
                .unwrap()
                .allowance
                .as_ref()
                .is_some_and(|left| left.percent == 90),
            "the refreshed figure must reach the row"
        );
        // An empty moment (no badge) does not ask even with the throttle
        // expired, so the gate really is the badge and not the throttle.
        tokio::time::advance(ALLOWANCE_EVERY).await;
        {
            let mut m = host.moment.write().unwrap();
            m.allowance = None;
        }
        tui.idle_beat();
        tokio::task::yield_now().await;
        assert!(
            pending.try_recv().is_err(),
            "a row without a badge must not be asked about"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_idle_reply_slower_than_the_throttle_still_lands() {
        let (host, tui) = assemble(Headless::new(100, 24));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.client.follow("lead");
        let (commands, _received) = mpsc::unbounded_channel();
        let (requests, mut pending) = mpsc::unbounded_channel();
        tui.client.connect(commands, Arc::new(Meter { requests }));
        let windows = vec![atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: false,
            resets_at: "17:51".into(),
            resets_in_seconds: 100,
            window_seconds: 18_000,
            used_percent: Some(99),
            calls_used: None,
            call_limit: None,
        }];
        {
            let mut m = host.moment.write().unwrap();
            m.allowance = crate::moment::Allowance::nearest(&windows, m.now);
        }
        tui.idle_beat();
        let answer = pending.recv().await.unwrap();
        // The reply takes longer than the throttle: the next beat fires while
        // the first ask is still out — and must not ask a second time.
        tokio::time::advance(ALLOWANCE_EVERY).await;
        tui.idle_beat();
        tokio::task::yield_now().await;
        assert!(
            pending.try_recv().is_err(),
            "one idle ask in flight at a time — a second would be its \
             same-generation out-of-order twin"
        );
        // The idle ask rides the current generation, so a reply within the
        // host deadline can still update the badge after the throttle interval.
        let refreshed = vec![atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: false,
            resets_at: "17:51".into(),
            resets_in_seconds: 100,
            window_seconds: 18_000,
            used_percent: Some(90),
            calls_used: None,
            call_limit: None,
        }];
        answer.send(reply(refreshed)).unwrap();
        tokio::task::yield_now().await;
        let allowance = host.moment.read().unwrap().allowance.clone().unwrap();
        assert_eq!(
            allowance.percent, 90,
            "a slow idle reply still lands — the idle ask does not retire it"
        );
        // The ask is done: the next beat asks again.
        tui.idle_beat();
        tokio::task::yield_now().await;
        assert!(
            pending.try_recv().is_ok(),
            "the in-flight marker cleared with the ask"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_unanswered_allowance_ask_releases_the_next_idle_poll() {
        let (host, tui) = assemble(Headless::new(100, 24));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.client.follow("lead");
        let (commands, _received) = mpsc::unbounded_channel();
        let (requests, mut pending) = mpsc::unbounded_channel();
        tui.client.connect(commands, Arc::new(Meter { requests }));
        let allowance = crate::moment::Allowance {
            label: "5h".into(),
            percent: 99,
            resets_at: String::new(),
            resets_by: None,
        };
        host.moment.write().unwrap().allowance = Some(allowance.clone());

        tui.idle_beat();
        let unanswered = pending.recv().await.unwrap();
        tokio::time::advance(ALLOWANCE_HOST_TIMEOUT).await;
        tokio::task::yield_now().await;
        assert!(unanswered.is_closed());
        assert_eq!(host.moment.read().unwrap().allowance, Some(allowance));

        tui.idle_beat();
        tokio::task::yield_now().await;
        pending.try_recv().unwrap().send(reply(vec![])).unwrap();
        tokio::task::yield_now().await;
        assert!(host.moment.read().unwrap().allowance.is_none());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_reply_from_before_a_run_of_failed_asks_still_lands() {
        let (host, tui) = assemble(Headless::new(100, 24));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.client.follow("lead");
        let (commands, _received) = mpsc::unbounded_channel();
        let (requests, mut pending) = mpsc::unbounded_channel();
        tui.client.connect(commands, Arc::new(Meter { requests }));
        let windows = vec![atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: false,
            resets_at: "17:51".into(),
            resets_in_seconds: 100,
            window_seconds: 18_000,
            used_percent: Some(100),
            calls_used: None,
            call_limit: None,
        }];
        let refused = || HostReply::Usage {
            windows: vec![],
            unavailable: Some("host refused".into()),
            plan: None,
            stats: None,
            stats_unavailable: None,
        };
        {
            let mut m = host.moment.write().unwrap();
            m.allowance = crate::moment::Allowance::nearest(&windows, m.now);
        }
        // The first ask is in flight. Its reply carries a DIFFERENT figure
        // from the one already on the row: the landing assert below must be
        // able to tell "the fresh reply landed" from "the stale state sat
        // there untouched".
        tui.check_allowance(false, false);
        let first = pending.recv().await.unwrap();
        let refreshed = vec![atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: false,
            resets_at: "17:51".into(),
            resets_in_seconds: 100,
            window_seconds: 18_000,
            used_percent: Some(40),
            calls_used: None,
            call_limit: None,
        }];
        // A full badge allows one immediate recheck: it fails.
        tui.check_allowance(true, false);
        pending.recv().await.unwrap().send(refused()).unwrap();
        tokio::task::yield_now().await;
        // ... and so does the next one, fired after the throttle window.
        tokio::time::advance(ALLOWANCE_EVERY).await;
        tui.check_allowance(false, false);
        pending.recv().await.unwrap().send(refused()).unwrap();
        tokio::task::yield_now().await;
        // The reply from the first ask is the freshest figure in hand: it
        // lands instead of being retired with the failed run that followed.
        first.send(reply(refreshed)).unwrap();
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        let m = host.moment.read().unwrap();
        assert!(
            m.allowance.as_ref().is_some_and(|left| left.percent == 40),
            "the freshest reply must outlive the failed asks after it"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn model_switch_clears_cached_quota_and_discards_the_old_pending_answer() {
        let (host, tui) = assemble(Headless::new(100, 24));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.client.follow("lead");
        let (commands, _received) = mpsc::unbounded_channel();
        let (requests, mut pending) = mpsc::unbounded_channel();
        tui.client.connect(commands, Arc::new(Meter { requests }));
        let windows = vec![atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: true,
            resets_at: "17:51".into(),
            resets_in_seconds: 100,
            window_seconds: 18_000,
            used_percent: Some(99),
            calls_used: None,
            call_limit: None,
        }];
        {
            let mut m = host.moment.write().unwrap();
            m.allowance = crate::moment::Allowance::nearest(&windows, m.now);
        }
        tui.check_allowance(false, false);
        let old = pending.recv().await.unwrap();
        tui.on_event(AgentEvent::Described {
            description: Box::new(AgentDescription {
                session: "lead".into(),
                model: Some("same-wire-name".into()),
                ..Default::default()
            }),
        });
        assert!(host.moment.read().unwrap().allowance.is_none());
        let new = pending.recv().await.unwrap();
        new.send(reply(vec![])).unwrap();
        tokio::task::yield_now().await;
        old.send(reply(windows)).unwrap();
        tokio::task::yield_now().await;
        assert!(host.moment.read().unwrap().allowance.is_none());
        assert!(
            !tui.allowance_nudged.load(Ordering::SeqCst),
            "a stale exhausted window must not issue a warning"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_prereply_from_the_previous_provider_never_lands_across_a_switch() {
        let (host, tui) = assemble(Headless::new(100, 24));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.client.follow("lead");
        let (commands, _received) = mpsc::unbounded_channel();
        let (requests, mut pending) = mpsc::unbounded_channel();
        tui.client.connect(commands, Arc::new(Meter { requests }));
        let windows = vec![atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: false,
            resets_at: "17:51".into(),
            resets_in_seconds: 100,
            window_seconds: 18_000,
            used_percent: Some(99),
            calls_used: None,
            call_limit: None,
        }];
        {
            let mut m = host.moment.write().unwrap();
            m.allowance = crate::moment::Allowance::nearest(&windows, m.now);
        }
        // A pre-switch ask is in flight: its reply is about the previous
        // provider and has not landed yet.
        tui.check_allowance(false, false);
        let pre = pending.recv().await.unwrap();
        // The model switches: the row is cleared and the failed-run
        // exemption must not reach across the switch.
        tui.on_event(AgentEvent::Described {
            description: Box::new(AgentDescription {
                session: "lead".into(),
                model: Some("same-wire-name".into()),
                ..Default::default()
            }),
        });
        assert!(host.moment.read().unwrap().allowance.is_none());
        // A post-switch ask lands fresh figures: the standing mark the
        // failed-run exemption is judged against now belongs to the NEW
        // provider's generation. The switch's own handler re-asks after
        // clearing the row, so the ask is already out here.
        pending
            .recv()
            .await
            .unwrap()
            .send(reply(vec![atomcode_host_api::UsageWindow {
                label: "5h".into(),
                exhausted: false,
                resets_at: "17:51".into(),
                resets_in_seconds: 100,
                window_seconds: 18_000,
                used_percent: Some(40),
                calls_used: None,
                call_limit: None,
            }]))
            .unwrap();
        tokio::task::yield_now().await;
        assert!(
            host.moment
                .read()
                .unwrap()
                .allowance
                .as_ref()
                .is_some_and(|left| left.percent == 40),
            "the post-switch figures land and stand"
        );
        // The next ask fails: the run of failed asks begins at the newest
        // generation.
        tokio::time::advance(ALLOWANCE_EVERY).await;
        tui.check_allowance(false, false);
        pending
            .recv()
            .await
            .unwrap()
            .send(HostReply::Usage {
                windows: vec![],
                unavailable: Some("host refused".into()),
                plan: None,
                stats: None,
                stats_unavailable: None,
            })
            .unwrap();
        tokio::task::yield_now().await;
        // The pre-switch reply finally arrives. It is older than the
        // switch's own generation — the exemption's reach ends at the
        // switch, so it must NOT write the previous provider's quota.
        pre.send(reply(windows)).unwrap();
        tokio::task::yield_now().await;
        assert!(
            host.moment
                .read()
                .unwrap()
                .allowance
                .as_ref()
                .is_some_and(|left| left.percent == 40),
            "a pre-switch reply must not land across a model switch: the \
             standing figures are newer than it"
        );
    }
}

#[cfg(test)]
mod usage_page_tests {
    use super::*;
    use crate::surface::Headless;
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};

    /// A host that answers both Usage questions at once and remembers which
    /// ones it was asked. `windows_only` is what tells the two askers apart:
    /// `true` is the status row's badge, `false` is the Usage page.
    struct Answering {
        asked: Arc<Mutex<Vec<bool>>>,
        windows: Arc<Mutex<Vec<atomcode_host_api::UsageWindow>>>,
    }

    #[async_trait]
    impl HostControl for Answering {
        async fn call(
            &self,
            command: HostCommand,
        ) -> Result<HostReply, atomcode_host_api::HostError> {
            let windows_only = match command {
                HostCommand::Usage { windows_only, .. } => windows_only,
                // `Context` and everything else: nothing to say, which the
                // page draws as "not asked" rather than as a figure.
                _ => return Ok(HostReply::Done),
            };
            self.asked.lock().unwrap().push(windows_only);
            Ok(HostReply::Usage {
                windows: self.windows.lock().unwrap().clone(),
                plan: None,
                stats: None,
                unavailable: None,
                stats_unavailable: None,
            })
        }
        fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
            mpsc::unbounded_channel().1
        }
    }

    fn window(used_percent: u8) -> atomcode_host_api::UsageWindow {
        atomcode_host_api::UsageWindow {
            label: "5h".into(),
            exhausted: false,
            resets_at: "14:17".into(),
            resets_in_seconds: 12_360,
            window_seconds: 18_000,
            used_percent: Some(used_percent),
            calls_used: None,
            call_limit: None,
        }
    }

    fn turn(turn: u64) -> AgentEvent {
        AgentEvent::TurnComplete {
            provider_failure: None,
            turn: Some(turn),
            reason: atomcode_kernel::event::StopReason::Stopped,
        }
    }

    /// The real screen, wired to the answering host. `app` is handed back so it
    /// outlives the context taken from it.
    fn wired(
        windows: Vec<atomcode_host_api::UsageWindow>,
    ) -> (
        Arc<Host>,
        Tui,
        App,
        Arc<Mutex<Vec<bool>>>,
        Arc<Mutex<Vec<atomcode_host_api::UsageWindow>>>,
    ) {
        let (host, tui) = assemble(Headless::new(100, 24));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.client.follow("lead");
        let asked = Arc::new(Mutex::new(Vec::new()));
        let answered = Arc::new(Mutex::new(windows));
        let (commands, _received) = mpsc::unbounded_channel();
        tui.client.connect(
            commands,
            Arc::new(Answering {
                asked: asked.clone(),
                windows: answered.clone(),
            }),
        );
        (host, tui, app, asked, answered)
    }

    /// Let the spawned ask finish: the host answers every call without waiting,
    /// so this is a handful of task switches rather than time.
    async fn settled() {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    fn page_asks(asked: &Mutex<Vec<bool>>) -> usize {
        asked.lock().unwrap().iter().filter(|w| !**w).count()
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_visible_usage_page_follows_the_turn_that_spent_the_allowance() {
        let (host, tui, _app, asked, answered) = wired(vec![window(12)]);
        tui.host.open_settings_on(crate::settings::Tab::Usage);
        assert!(tui.usage_page_visible(), "the page is the one on screen");
        assert!(
            host.moment.read().unwrap().usage.is_none(),
            "the panel was opened here without the ask the `/usage` command makes"
        );
        // What the turn just spent: the host's next answer says more is gone.
        *answered.lock().unwrap() = vec![window(37)];
        tui.on_event(turn(1));
        settled().await;
        let usage = host
            .moment
            .read()
            .unwrap()
            .usage
            .clone()
            .expect("the turn ending re-asked for the page");
        assert_eq!(
            usage.windows.first().and_then(|w| w.used_percent),
            Some(37),
            "the page drew the figures the host answered with, not the ones it opened on"
        );
        assert!(
            page_asks(&asked) >= 1,
            "the page's own question (windows_only: false) went out"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn no_usage_page_request_while_the_page_is_not_on_screen() {
        let (host, tui, _app, asked, _answered) = wired(vec![window(10)]);
        // Panel down: only the badge's own question, which is the behaviour
        // that was already there.
        tui.on_event(turn(1));
        settled().await;
        assert!(
            asked
                .lock()
                .unwrap()
                .iter()
                .all(|windows_only| *windows_only),
            "with no panel up, only the status row asks"
        );
        assert!(host.moment.read().unwrap().usage.is_none());

        // Panel up, but on another page.
        tui.host.open_settings_on(crate::settings::Tab::Config);
        asked.lock().unwrap().clear();
        tokio::time::advance(ALLOWANCE_EVERY).await;
        tui.on_event(turn(2));
        settled().await;
        assert!(
            asked
                .lock()
                .unwrap()
                .iter()
                .all(|windows_only| *windows_only),
            "a page nobody is on is not re-asked"
        );
        assert!(
            host.moment.read().unwrap().usage.is_none(),
            "and its figures are not written"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn moving_onto_the_usage_tab_asks_for_the_page() {
        let (host, tui, _app, asked, _answered) = wired(vec![window(20)]);
        tui.host.open_settings_on(crate::settings::Tab::Config);
        asked.lock().unwrap().clear();
        // Config -> Status, and the page is still not the one that needs a host.
        tui.run_settings_key(crate::surface::KeyPress::plain(crate::surface::Key::Tab));
        settled().await;
        assert_eq!(
            page_asks(&asked),
            0,
            "the status page is not the usage page"
        );
        // Status -> Usage: now the figures are owed.
        tui.run_settings_key(crate::surface::KeyPress::plain(crate::surface::Key::Tab));
        settled().await;
        assert_eq!(page_asks(&asked), 1, "coming onto the page asks for it");
        assert_eq!(
            host.moment
                .read()
                .unwrap()
                .usage
                .as_ref()
                .and_then(|page| page.windows.first())
                .and_then(|w| w.used_percent),
            Some(20)
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn the_turn_end_reask_stays_inside_the_allowance_throttle() {
        let (_host, tui, _app, asked, _answered) = wired(vec![window(5)]);
        tui.host.open_settings_on(crate::settings::Tab::Usage);
        asked.lock().unwrap().clear();
        tui.on_event(turn(1));
        settled().await;
        assert_eq!(page_asks(&asked), 1);
        // A second turn inside the throttle is the same figures, not a question.
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        tui.on_event(turn(2));
        settled().await;
        assert_eq!(
            page_asks(&asked),
            1,
            "a run of turns is one question, held to ALLOWANCE_EVERY"
        );
        // Past the throttle, the next turn asks again.
        tokio::time::advance(ALLOWANCE_EVERY).await;
        tui.on_event(turn(3));
        settled().await;
        assert_eq!(page_asks(&asked), 2);
    }

    /// A host that answers only when the test says so — what a slow host looks
    /// like without waiting for one, and the only way to hold a reply past the
    /// throttle a re-ask rides.
    struct Deferred {
        requests: mpsc::UnboundedSender<tokio::sync::oneshot::Sender<HostReply>>,
    }

    #[async_trait]
    impl HostControl for Deferred {
        async fn call(
            &self,
            command: HostCommand,
        ) -> Result<HostReply, atomcode_host_api::HostError> {
            if !matches!(
                command,
                HostCommand::Context { .. } | HostCommand::Usage { .. }
            ) {
                return Ok(HostReply::Done);
            }
            let (send, receive) = tokio::sync::oneshot::channel();
            self.requests.send(send).unwrap();
            Ok(receive.await.unwrap())
        }
        fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
            mpsc::unbounded_channel().1
        }
    }

    /// The real screen, wired to the deferred host: every question it asks is
    /// handed to the test, in the order it was asked.
    fn deferred() -> (
        Arc<Host>,
        Tui,
        App,
        mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<HostReply>>,
    ) {
        let (host, tui) = assemble(Headless::new(100, 24));
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        *tui.ctx.lock().unwrap() = Some(app.context());
        tui.client.follow("lead");
        let (commands, _received) = mpsc::unbounded_channel();
        let (requests, pending) = mpsc::unbounded_channel();
        tui.client
            .connect(commands, Arc::new(Deferred { requests }));
        (host, tui, app, pending)
    }

    fn usage_reply(windows: Vec<atomcode_host_api::UsageWindow>) -> HostReply {
        HostReply::Usage {
            windows,
            plan: None,
            stats: None,
            unavailable: None,
            stats_unavailable: None,
        }
    }

    fn page(windows: Vec<atomcode_host_api::UsageWindow>) -> crate::settings::UsagePage {
        crate::settings::UsagePage {
            context: None,
            windows,
            plan: None,
            stats: None,
            unavailable: None,
            stats_unavailable: None,
        }
    }

    /// The figure the page draws for its first window — `None` is "not asked".
    fn shown(host: &Host) -> Option<u8> {
        host.moment
            .read()
            .unwrap()
            .usage
            .as_ref()
            .and_then(|page| page.windows.first())
            .and_then(|window| window.used_percent)
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_slow_reply_still_lands_on_the_page() {
        let (host, tui, _app, mut pending) = deferred();
        tui.host.open_settings_on(crate::settings::Tab::Usage);
        tui.fetch_usage();
        pending.recv().await.unwrap().send(HostReply::Done).unwrap();
        let windows = pending.recv().await.unwrap();
        // The windows question is still out when the throttle expires: the
        // beat's re-ask must not retire the reply it is still carrying.
        tokio::time::advance(ALLOWANCE_EVERY).await;
        tui.idle_beat();
        settled().await;
        assert!(
            pending.try_recv().is_err(),
            "one page ask in flight at a time — a second would be its twin"
        );
        windows.send(usage_reply(vec![window(42)])).unwrap();
        settled().await;
        assert_eq!(
            shown(&host),
            Some(42),
            "a reply slower than the throttle still reaches the page"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_reply_the_page_has_moved_past_does_not_overwrite_it() {
        let (host, tui, _app, mut pending) = deferred();
        tui.host.open_settings_on(crate::settings::Tab::Usage);
        tui.fetch_usage();
        pending.recv().await.unwrap().send(HostReply::Done).unwrap();
        let older = pending.recv().await.unwrap();
        // Asked again before the first answer comes back.
        tui.fetch_usage();
        pending.recv().await.unwrap().send(HostReply::Done).unwrap();
        let newer = pending.recv().await.unwrap();
        newer.send(usage_reply(vec![window(37)])).unwrap();
        settled().await;
        assert_eq!(shown(&host), Some(37));
        older.send(usage_reply(vec![window(12)])).unwrap();
        settled().await;
        assert_eq!(
            shown(&host),
            Some(37),
            "the superseded reply is dropped rather than drawn over it"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_reply_for_a_session_this_screen_left_does_not_land() {
        let (host, tui, _app, mut pending) = deferred();
        tui.host.open_settings_on(crate::settings::Tab::Usage);
        tui.fetch_usage();
        pending.recv().await.unwrap().send(HostReply::Done).unwrap();
        let windows = pending.recv().await.unwrap();
        tui.client.follow("member");
        windows.send(usage_reply(vec![window(55)])).unwrap();
        settled().await;
        assert_eq!(
            shown(&host),
            None,
            "another session's figures are not written on this page"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_host_that_answers_neither_question_leaves_the_page_as_it_was() {
        let (host, tui, _app, mut pending) = deferred();
        tui.host.open_settings_on(crate::settings::Tab::Usage);
        host.moment.write().unwrap().usage = Some(page(vec![window(9)]));
        tui.fetch_usage();
        let asked = pending.recv().await.unwrap();
        tokio::time::advance(ALLOWANCE_HOST_TIMEOUT).await;
        settled().await;
        assert!(asked.is_closed(), "the ask gave up at its deadline");
        assert_eq!(
            shown(&host),
            Some(9),
            "the page kept what it had rather than blanking"
        );
    }
}

#[cfg(test)]
mod ask_route_tests {
    use super::*;
    use crate::surface::Key;

    fn press(key: Key) -> crate::surface::KeyPress {
        crate::surface::KeyPress::plain(key)
    }

    #[test]
    fn a_committed_tail_goes_to_the_draft_not_the_panel() {
        assert!(matches!(
            route_ask_key(true, false, &press(Key::Char('m'))),
            AskKeyRoute::Composer('m')
        ));
    }

    #[test]
    fn a_composer_stepped_aside_never_takes_the_key() {
        // With the panel mounted the composer is hidden: the key must not be
        // written into a field nobody can see.
        assert!(matches!(
            route_ask_key(true, true, &press(Key::Char('m'))),
            AskKeyRoute::Panel
        ));
    }

    #[test]
    fn digits_stay_with_the_panel_even_over_a_draft() {
        assert!(matches!(
            route_ask_key(true, false, &press(Key::Char('1'))),
            AskKeyRoute::Panel
        ));
    }

    #[test]
    fn an_empty_composer_leaves_the_keys_with_the_panel() {
        assert!(matches!(
            route_ask_key(false, false, &press(Key::Char('y'))),
            AskKeyRoute::Panel
        ));
    }

    #[test]
    fn navigation_keys_stay_with_the_panel_while_the_draft_holds_text() {
        for key in [Key::Enter, Key::Esc, Key::Up, Key::Tab] {
            assert!(
                matches!(route_ask_key(true, false, &press(key)), AskKeyRoute::Panel),
                "navigation key stays with the panel"
            );
        }
    }

    #[test]
    fn approval_dispatch_requires_the_presented_request_and_selection() {
        use atomcode_capabilities::tools::approval::APPROVAL_KIND;
        use tokio::sync::oneshot::error::TryRecvError;
        let approval = || {
            crate::ask::question_for(
                APPROVAL_KIND,
                &serde_json::json!({"tool": "write_file", "args": r#"{"file_path":"note.txt"}"#}),
                &[],
            )
            .expect("a tool approval")
        };

        for mounted in [false, true] {
            let (host, tui) = assemble(Headless::new(100, 30));
            if mounted {
                host.modules
                    .add_view(Arc::new(
                        crate::module::Mounted::<crate::modules::ask::Ask>::new(),
                    ))
                    .unwrap();
            }
            let (id, mut answer) = host.asks.push_with_id(approval());
            for key in [Key::Char('1'), Key::Down, Key::Enter] {
                tui.answer_question(press(key), None, None);
            }
            assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));

            host.sync_asking();
            let (shown, _) = tui.paint((100, 30));
            assert_eq!(shown.unwrap().id, id);
            tui.answer_question(press(Key::Down), shown, shown.map(|seen| seen.id));
            tui.answer_question(press(Key::Enter), shown, shown.map(|seen| seen.id));
            assert_eq!(
                answer.try_recv(),
                Err(TryRecvError::Empty),
                "selection has not been painted"
            );
            let (selected, _) = tui.paint((100, 30));
            assert_eq!(selected.unwrap().selected, Some(0));

            let (next, mut next_answer) = host.asks.push_with_id(approval());
            assert!(host.asks.withdraw(id));
            host.sync_asking();
            tui.answer_question(press(Key::Enter), selected, selected.map(|seen| seen.id));
            assert_eq!(next_answer.try_recv(), Err(TryRecvError::Empty));

            let (next_shown, _) = tui.paint((100, 30));
            assert_eq!(next_shown.unwrap().id, next);
            tui.answer_question(press(Key::Down), next_shown, next_shown.map(|seen| seen.id));
            let (next_selected, _) = tui.paint((100, 30));
            tui.answer_question(
                press(Key::Enter),
                next_selected,
                next_selected.map(|seen| seen.id),
            );
            assert_eq!(
                next_answer.try_recv(),
                Ok(Some(crate::ask::Reply::from("allow")))
            );
        }
    }

    #[test]
    fn an_approval_declines_without_a_receipt_but_not_over_another_request() {
        use atomcode_capabilities::tools::approval::APPROVAL_KIND;
        use tokio::sync::oneshot::error::TryRecvError;
        let approval = || {
            crate::ask::question_for(
                APPROVAL_KIND,
                &serde_json::json!({"tool": "write_file", "args": r#"{"file_path":"note.txt"}"#}),
                &[],
            )
            .expect("a tool approval")
        };
        let (host, tui) = assemble(Headless::new(100, 30));
        let (old, _old_answer) = host.asks.push_with_id(approval());
        let (id, mut answer) = host.asks.push_with_id(approval());
        assert!(host.asks.withdraw(old));
        host.sync_asking();

        // Pressed over the request it replaced: that Esc was declining that one.
        tui.answer_question(press(Key::Esc), None, Some(old));
        assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
        // Picking still needs the frame; saying no does not.
        tui.answer_question(press(Key::Down), None, None);
        assert_eq!(answer.try_recv(), Err(TryRecvError::Empty));
        tui.answer_question(press(Key::Esc), None, None);
        assert_eq!(answer.try_recv(), Ok(None));
    }

    #[test]
    fn queued_confirmation_cannot_pick_up_a_later_selection_or_mouse_layout() {
        let before = ApprovalInput {
            presentation: crate::ask::PresentedApproval {
                id: 1,
                selected: None,
            },
            frame: 1,
        };
        let after = ApprovalInput {
            presentation: crate::ask::PresentedApproval {
                id: 1,
                selected: Some(0),
            },
            frame: 2,
        };
        let enter = Input::Key(press(Key::Enter));
        assert!(before.for_input(&enter, after).is_none());
        assert_eq!(after.for_input(&enter, after).unwrap().selected, Some(0));

        let click = Input::Mouse(crate::surface::Click::Press, 0, 0);
        assert!(before.for_input(&click, after).is_none());
        assert!(after.for_input(&click, after).is_some());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn queued_keys_keep_the_approval_seen_when_they_arrived() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let (wake, mut received) = mpsc::unbounded_channel();
        // The input reader replays short candidate lines as individual keys.
        let keys = futures::stream::iter(
            [
                KeyCode::Char('1'),
                KeyCode::Enter,
                KeyCode::Char('2'),
                KeyCode::Enter,
            ]
            .map(|key| Event::Key(KeyEvent::new(key, KeyModifiers::NONE))),
        );
        let sampled = std::cell::Cell::new(0);
        pump_input(
            keys,
            wake,
            || false,
            false,
            || {
                let frame = sampled.get();
                sampled.set(frame + 1);
                Some(ApprovalInput {
                    presentation: crate::ask::PresentedApproval {
                        id: 1,
                        selected: (frame > 0).then_some(0),
                    },
                    frame,
                })
            },
        )
        .await;
        assert!(
            matches!(received.try_recv(), Ok(Wake::InputOverApproval(Input::Key(key), receipt))
            if key.key == Key::Char('1') && receipt.presentation.selected.is_none())
        );
        assert!(
            matches!(received.try_recv(), Ok(Wake::InputOverApproval(Input::Key(key), receipt))
            if key.key == Key::Enter && receipt.presentation.selected == Some(0))
        );
    }
}

#[cfg(test)]
mod display_history_tests {
    use super::*;
    use atomcode_kernel::session::{history, SessionEvent};

    struct Noop;
    #[async_trait]
    impl HostControl for Noop {
        async fn call(&self, _: HostCommand) -> Result<HostReply, atomcode_host_api::HostError> {
            Ok(HostReply::Done)
        }
        fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
            mpsc::unbounded_channel().1
        }
    }
    fn events() -> Vec<LoggedEvent> {
        (1..=25)
            .flat_map(|turn| {
                [
                    SessionEvent::TurnStart { turn },
                    SessionEvent::UserMessage {
                        turn,
                        text: format!("prompt {turn}"),
                        images: vec![],
                    },
                    SessionEvent::AssistantMessage {
                        turn,
                        round: 1,
                        text: format!("answer {turn}"),
                        reasoning: String::new(),
                        tool_calls: vec![],
                        reasoning_blocks: vec![],
                        meta: None,
                    },
                    SessionEvent::TurnEnd {
                        turn,
                        stop: atomcode_kernel::event::StopReason::Stopped,
                        error: None,
                    },
                ]
            })
            .enumerate()
            .map(|(i, event)| LoggedEvent {
                seq: i as u64 + 1,
                at: i as u64,
                event,
            })
            .collect()
    }
    fn reply(events: &[LoggedEvent], cursor: Option<&history::Cursor>) -> HostReply {
        let (range, page) = history::range("lead", events, cursor, 8).unwrap();
        HostReply::DisplayHistory {
            page,
            seed: crate::history::state_seed("lead", &events[..range.start]),
        }
    }
    #[test]
    fn paged_history_keeps_one_welcome_above_every_page_in_both_arrival_orders() {
        for opening_first in [false, true] {
            let (host, tui) = assemble(crate::surface::Headless::new(80, 24));
            host.modules
                .add_producer(crate::modules::welcome::Welcome::new(Arc::new(
                    crate::content::Brand::default(),
                )))
                .unwrap();
            host.modules
                .add_producer(Arc::new(crate::modules::transcript::Transcript::default()))
                .unwrap();
            tui.client.follow("lead");
            if opening_first {
                assert!(host.open_conversation(crate::block::Coord::default(), &Default::default()));
            }
            tui.client
                .view
                .lock()
                .unwrap()
                .sessions
                .get_mut("lead")
                .unwrap()
                .history_request = Some(1);
            assert!(tui.accept_history("lead", 1, true, None, Ok(reply(&events(), None))));
            if !opening_first {
                assert!(host.open_conversation(crate::block::Coord::default(), &Default::default()));
            }
            let live = host.stream.write().unwrap().writer("test-live").open(
                crate::block::Coord::default(),
                Arc::new(crate::content::NoticeBlock {
                    detail: "live".into(),
                }),
            );
            host.moment.write().unwrap().scroll = crate::moment::ScrollPos(7);
            host.moment.write().unwrap().input = "draft".into();
            let mut request = 2;
            loop {
                let cursor = tui.client.view.lock().unwrap().sessions["lead"]
                    .history
                    .clone();
                let Some(cursor) = cursor else {
                    break;
                };
                tui.client
                    .view
                    .lock()
                    .unwrap()
                    .sessions
                    .get_mut("lead")
                    .unwrap()
                    .history_request = Some(request);
                assert!(tui.accept_history(
                    "lead",
                    request,
                    false,
                    Some(cursor.clone()),
                    Ok(reply(&events(), Some(&cursor)))
                ));
                let stream = host.stream.read().unwrap();
                assert_eq!(stream.slots()[0].block().content.kind(), "welcome");
                assert_eq!(
                    stream
                        .slots()
                        .iter()
                        .filter(|s| s.block().content.kind() == "welcome")
                        .count(),
                    1
                );
                assert!(!stream.get(live).unwrap().is_settled());
                drop(stream);
                assert!(
                    !host.open_conversation(crate::block::Coord::default(), &Default::default())
                );
                assert_eq!(host.moment.read().unwrap().scroll.0, 7);
                assert_eq!(host.moment.read().unwrap().input, "draft");
                request += 1;
            }
            assert!(request > 2, "older pages were actually fetched");
            host.switch_view();
            assert!(host.open_conversation(crate::block::Coord::default(), &Default::default()));
            assert_eq!(host.stream.read().unwrap().len(), 1);
        }
    }
    #[test]
    fn bounded_bootstrap_subscribes_after_watermark_and_old_pages_preserve_live_state() {
        let (host, tui) = assemble(crate::surface::Headless::new(80, 24));
        let (send, mut commands) = mpsc::unbounded_channel();
        tui.client.connect(send, Arc::new(Noop));
        tui.client.follow("lead");
        commands.try_recv().unwrap();
        tui.client
            .view
            .lock()
            .unwrap()
            .sessions
            .get_mut("lead")
            .unwrap()
            .history_request = Some(1);
        assert!(tui.accept_history("lead", 1, true, None, Ok(reply(&events(), None))));
        assert!(matches!(
            commands.try_recv().unwrap(),
            AgentCommand::Subscribe { from: 101, .. }
        ));
        assert_eq!(tui.client.root_high(), 100);
        assert_eq!(
            tui.client
                .events()
                .iter()
                .filter(|e| matches!(e.event, SessionEvent::UserMessage { .. }))
                .count(),
            8
        );
        host.moment.write().unwrap().input = "unsent draft".into();
        let live = host.stream.write().unwrap().writer("test-live").open(
            crate::block::Coord::default(),
            Arc::new(crate::content::NoticeBlock {
                detail: "live".into(),
            }),
        );
        let cursor = tui.client.view.lock().unwrap().sessions["lead"]
            .history
            .clone()
            .unwrap();
        tui.client
            .view
            .lock()
            .unwrap()
            .sessions
            .get_mut("lead")
            .unwrap()
            .history_request = Some(2);
        assert!(tui.accept_history(
            "lead",
            2,
            false,
            Some(cursor.clone()),
            Ok(reply(&events(), Some(&cursor)))
        ));
        assert_eq!(host.moment.read().unwrap().input, "unsent draft");
        assert_eq!(tui.client.root_high(), 100);
        assert!(host.stream.write().unwrap().writer("test-live").amend(
            live,
            Arc::new(crate::content::NoticeBlock {
                detail: "continued".into()
            })
        ));
        assert_eq!(
            tui.client
                .events()
                .iter()
                .filter(|e| matches!(e.event, SessionEvent::UserMessage { .. }))
                .count(),
            16
        );
        assert_eq!(
            tui.client
                .events()
                .iter()
                .map(|e| e.seq)
                .collect::<HashSet<_>>()
                .len(),
            tui.client.events().len()
        );
        tui.client
            .view
            .lock()
            .unwrap()
            .sessions
            .get_mut("lead")
            .unwrap()
            .history_request = Some(3);
        tui.client.keep(&Committed {
            session: "lead".into(),
            seq: 101,
            at: 101,
            event: SessionEvent::Interrupted {
                turn: 25,
                undone: true,
            },
        });
        let views = tui.client.view.lock().unwrap();
        assert_eq!(
            views.sessions["lead"].history.as_ref().unwrap().revision,
            101
        );
        assert_eq!(views.sessions["lead"].history_request, None);
    }
    /// The view kept for redrawing a session holds what a resumed one would:
    /// a round's deltas go once its message arrives, those still streaming stay.
    #[test]
    fn the_kept_view_drops_a_rounds_chunks_once_its_message_is_in() {
        let (_, tui) = assemble(crate::surface::Headless::new(80, 24));
        tui.client.follow("lead");
        let mut seq = 0;
        let mut keep = |event: SessionEvent| {
            seq += 1;
            tui.client.keep(&Committed {
                session: "lead".into(),
                seq,
                at: seq,
                event,
            });
        };
        let chunk = |round| SessionEvent::AssistantChunk {
            turn: 1,
            round,
            delta: "字".into(),
            reasoning: false,
        };
        keep(SessionEvent::TurnStart { turn: 1 });
        for _ in 0..500 {
            keep(chunk(1));
        }
        keep(SessionEvent::AssistantMessage {
            turn: 1,
            round: 1,
            text: "字".repeat(500),
            reasoning: String::new(),
            tool_calls: vec![],
            reasoning_blocks: vec![],
            meta: None,
        });
        keep(chunk(2));

        let kinds: Vec<_> = tui
            .client
            .events()
            .into_iter()
            .map(|e| match e.event {
                SessionEvent::TurnStart { .. } => "start",
                SessionEvent::AssistantMessage { .. } => "message",
                SessionEvent::AssistantChunk { round: 2, .. } => "streaming",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["start", "message", "streaming"]);
    }
    #[test]
    fn the_status_directory_follows_the_member_on_screen() {
        let (host, tui) = assemble(crate::surface::Headless::new(100, 24));
        tui.client.follow("lead");
        host.set_session_dir("/main");
        for (session, working_dir) in [
            ("lead/dev", Some("/worktrees/dev")),
            ("lead/reviewer", None),
        ] {
            tui.on_event(AgentEvent::AgentAdded {
                description: Box::new(AgentDescription {
                    session: session.into(),
                    parent: Some("lead".into()),
                    working_dir: working_dir.map(str::to_owned),
                    ..Default::default()
                }),
            });
        }
        assert!(tui.look_at("lead/dev"));
        assert_eq!(
            host.moment.read().unwrap().member_cwd.as_deref(),
            Some("/worktrees/dev")
        );
        assert!(tui.look_at("lead/reviewer"));
        assert!(host.moment.read().unwrap().member_cwd.is_none());

        // A late description from the first member cannot change the second.
        tui.on_event(AgentEvent::Described {
            description: Box::new(AgentDescription {
                session: "lead/dev".into(),
                working_dir: Some("/worktrees/dev-moved".into()),
                ..Default::default()
            }),
        });
        assert!(host.moment.read().unwrap().member_cwd.is_none());
        assert!(tui.look_at("lead/dev"));
        assert_eq!(
            host.moment.read().unwrap().member_cwd.as_deref(),
            Some("/worktrees/dev-moved")
        );
        assert!(tui.look_at("lead"));
        let moment = host.moment.read().unwrap();
        assert!(moment.member_cwd.is_none());
        assert_eq!(moment.cwd, "/main");
    }

    #[test]
    fn a_leads_old_page_does_not_prepend_into_a_member_now_on_screen() {
        let (host, tui) = assemble(crate::surface::Headless::new(80, 24));
        tui.client.follow("lead");
        tui.client
            .view
            .lock()
            .unwrap()
            .sessions
            .get_mut("lead")
            .unwrap()
            .history_request = Some(1);
        tui.accept_history("lead", 1, true, None, Ok(reply(&events(), None)));
        let cursor = tui.client.view.lock().unwrap().sessions["lead"]
            .history
            .clone()
            .unwrap();
        tui.client
            .view
            .lock()
            .unwrap()
            .sessions
            .get_mut("lead")
            .unwrap()
            .history_request = Some(2);
        tui.look_at("member");
        let before = host.stream.read().unwrap().len();
        tui.accept_history(
            "lead",
            2,
            false,
            Some(cursor.clone()),
            Ok(reply(&events(), Some(&cursor))),
        );
        assert_eq!(tui.client.session(), "member");
        assert_eq!(host.stream.read().unwrap().len(), before);
        assert_eq!(
            tui.client.view.lock().unwrap().sessions["lead"]
                .events
                .iter()
                .filter(|e| matches!(e.event, SessionEvent::UserMessage { .. }))
                .count(),
            16
        );
    }
    #[test]
    fn a_late_page_from_an_earlier_view_of_the_same_session_is_ignored() {
        let (_, tui) = assemble(crate::surface::Headless::new(80, 24));
        tui.client.follow("lead");
        tui.client
            .view
            .lock()
            .unwrap()
            .sessions
            .get_mut("lead")
            .unwrap()
            .history_request = Some(1);
        tui.client.follow("other");
        tui.client.follow("lead");
        tui.client
            .view
            .lock()
            .unwrap()
            .sessions
            .get_mut("lead")
            .unwrap()
            .history_request = Some(2);
        assert!(!tui.accept_history("lead", 1, true, None, Ok(reply(&events(), None))));
        assert!(tui.client.events().is_empty());
        assert_eq!(
            tui.client.view.lock().unwrap().sessions["lead"].history_request,
            Some(2)
        );
    }
}

#[cfg(test)]
mod tool_image_tests {
    use super::*;
    use atomcode_harness::session::SessionEvent;
    use atomcode_kernel::message::ImageContent;
    use base64::Engine as _;

    fn png(bytes: &[u8]) -> ImageContent {
        ImageContent {
            media_type: "image/png".into(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    #[test]
    fn preview_files_follow_exact_bytes_and_are_private_and_temporary() {
        let (_, tui) = assemble(crate::surface::Headless::new(80, 24));
        let first = png(crate::terminal_image::MASCOT_PNG);
        let second = png(crate::terminal_image::MASCOT_WAIT_PNG);
        let a = tui.image_temp_file(Some(first.clone())).unwrap();
        let b = tui.image_temp_file(Some(second)).unwrap();
        assert_ne!(a, b);
        assert_eq!(a, tui.image_temp_file(Some(first)).unwrap());
        assert_eq!(
            std::fs::read(&a).unwrap(),
            crate::terminal_image::MASCOT_PNG
        );
        assert!(tui.image_temp_file(None).is_err());
        for bad in [
            ImageContent {
                media_type: "image/svg+xml".into(),
                data: "PHN2Zz4=".into(),
            },
            ImageContent {
                media_type: "image/png".into(),
                data: "not base64".into(),
            },
            png(b"not png"),
        ] {
            assert!(tui.image_temp_file(Some(bad)).is_err());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&a).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(tui);
        assert!(!a.exists() && !b.exists());
    }

    #[derive(Default)]
    struct Opened(Mutex<Vec<std::path::PathBuf>>);
    #[async_trait]
    impl atomcode_capabilities::tools::Opener for Opened {
        fn describe(&self) -> String {
            "test viewer".into()
        }
        async fn open(
            &self,
            target: &atomcode_capabilities::tools::OpenTarget,
        ) -> Result<String, String> {
            if let atomcode_capabilities::tools::OpenTarget::Path(path) = target {
                self.0.lock().unwrap().push(path.clone());
            }
            Ok(String::new())
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn each_returned_picture_has_its_own_click_target_and_opens_its_own_bytes() {
        let (host, mut tui) = assemble(crate::surface::Headless::new(80, 40));
        host.modules
            .add_producer(crate::modules::transcript::Transcript::new())
            .unwrap();
        let opened = Arc::new(Opened::default());
        tui.opener = opened.clone();
        host.absorb(&SessionEvent::ToolResultLogged {
            turn: 1,
            round: 1,
            call_id: "unpaired".into(),
            content: "ok".into(),
            is_error: false,
            images: vec![
                png(crate::terminal_image::MASCOT_PNG),
                png(crate::terminal_image::MASCOT_WAIT_PNG),
            ],
        });
        let frame = host.compose((80, 40));
        let rect = frame.part("stream").unwrap().rect;
        let mut targets = Vec::new();
        for y in rect.y..rect.bottom() {
            if let Some((id, "tool_image")) = host.block_at(2, y) {
                if !targets.iter().any(|(prior, _)| *prior == id) {
                    targets.push((id, y));
                }
            }
        }
        assert_eq!(targets.len(), 2);
        for (_, y) in targets {
            tui.act(Action::ClickAt(2, y), &tui.client);
        }
        tokio::task::yield_now().await;
        let paths = opened.0.lock().unwrap().clone();
        assert_eq!(paths.len(), 2);
        assert_eq!(
            std::fs::read(&paths[0]).unwrap(),
            crate::terminal_image::MASCOT_PNG
        );
        assert_eq!(
            std::fs::read(&paths[1]).unwrap(),
            crate::terminal_image::MASCOT_WAIT_PNG
        );
        assert!(host.moment.read().unwrap().attachments.is_empty());
    }
}
