//! Several sessions' live views, each in its own hub.
//!
//! A [`LiveViewHub`] holds ONE runtime's view: its binding, its snapshot, its
//! pending requests, its event stream. Several sessions each need their own,
//! so this keeps one hub per session and says which one a request is about.
//!
//! **Why a registry rather than a hub with several bindings.** The hub's
//! methods all speak about "the" binding — [`LiveViewHub::binding`],
//! [`LiveViewHub::submit`], [`LiveViewHub::respond`],
//! [`LiveViewHub::cancel`]. Rewriting them to take a session id would touch
//! every one of them, and most would grow a parameter the caller usually
//! already knows. One hub per session leaves `LiveViewHub` as it is: the
//! routing happens here, in one place, and each hub keeps doing what it
//! already did.
//!
//! **Which session a request is about.** Three shapes, in the order they are
//! decided:
//!
//! 1. A request that names a session (`/live/message?session_id=…`,
//!    `import_patch(session, …)`) goes to that session's hub.
//! 2. A request that carries a binding (the event pump publishing a runtime's
//!    events, a provider reload) goes to the hub that binding belongs to.
//! 3. A request that names neither (`/live/stop`, `/live/cancel`) goes to the
//!    **current** session — the one the daemon is currently serving. That is
//!    what those endpoints always meant: "stop the turn this daemon is
//!    running", which was unambiguous when there was only ever one.
//!
//! **The current session is a default, not a second owner.** It changes when
//! a request names a different session, and it is dropped when that session's
//! runtime goes away. A session that is not current keeps its hub, its
//! runtime and its pending requests — so a second window on another project
//! does not disturb the first one.
//!
//! **A request about no session at all** gets an empty hub: unbound, so
//! every call on it answers `HubError::Unbound`. That is what the single hub
//! used to answer before anything was bound, and it is what a client that
//! asks about a session nobody started should hear.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::live_hub::{HubError, LiveBinding, LiveViewHub};

/// The one registry of this process.
///
/// The daemon's hub lives here rather than in `native_live`, because a hub
/// reports its session moves to the registry that routes by session id — and
/// that registry has to be the one the daemon actually uses.
pub fn registry() -> &'static HubRegistry {
    static REGISTRY: OnceLock<HubRegistry> = OnceLock::new();
    REGISTRY.get_or_init(HubRegistry::new)
}

/// The one unbound hub, shared by every request that names no session.
///
/// It carries a broadcast channel, so building one per request would allocate
/// and drop a channel for nothing.
pub(crate) fn unbound_hub() -> Arc<LiveViewHub> {
    static UNBOUND: OnceLock<Arc<LiveViewHub>> = OnceLock::new();
    UNBOUND.get_or_init(|| Arc::new(LiveViewHub::new())).clone()
}

/// The hubs of every session this daemon knows about.
pub struct HubRegistry {
    state: Arc<Mutex<RegistryState>>,
}

#[derive(Default)]
struct RegistryState {
    /// One hub per session id.
    hubs: HashMap<String, Arc<LiveViewHub>>,
    /// The session a request that names none is about.
    current: Option<String>,
    /// What each hub speaks for, as the registry understands it.
    ///
    /// The registry is told when a hub moves, so it knows without asking the
    /// hub — and asking would mean taking the hub's own lock while holding
    /// this one. A hub with no entry here is unbound, and may be adopted.
    speaks_for: HashMap<u64, String>,
    /// The newest move report applied per hub.
    ///
    /// A move is reported after the hub's lock is released, so two moves can
    /// arrive out of order. The number says which is newer, and an older one is
    /// ignored — applying it would route the session back to where it came from.
    move_sequences: HashMap<u64, u64>,
}

impl HubRegistry {
    /// A registry with no sessions yet.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(RegistryState::default())),
        }
    }

    /// The hub for `session`, creating it if this session is new.
    ///
    /// The session becomes the current one: a request that names a session is
    /// a request about the session the client is talking to.
    ///
    /// **An alias is not reused.** A hub that moved to another session leaves
    /// its old name behind, so a late event naming the old session still finds
    /// the hub that owns it. Handing that alias to a **new** runtime for the
    /// old session would give it a hub that speaks for the session that moved —
    /// and its bind would take over a live runtime's view. So a hub whose own
    /// binding names another session is not this session's hub: this session
    /// gets its own.
    pub fn hub_for(&self, session: &str) -> Arc<LiveViewHub> {
        let mut state = self.lock();
        // Whether the entry under this name may be reused is decided **under
        // this lock**, from what the registry already knows about the hub — not
        // by asking the hub, which would mean taking the hub's lock while
        // holding this one (and deciding outside the lock would let the hub
        // move in between: a runtime would then take over a hub that already
        // speaks for another session).
        //
        // The entry is read **once**: what the reuse decision needs and what is
        // handed out are the same hub.
        let existing = state.hubs.get(session).cloned();
        let reusable = existing
            .as_ref()
            .map(|hub| {
                match state.speaks_for.get(&hub.hub_id()) {
                    // The hub speaks for this session.
                    Some(speaks) => speaks == session,
                    // An unbound hub is nobody's: it may be adopted.
                    None => true,
                }
            })
            .unwrap_or(false);
        let hub = match existing {
            Some(hub) if reusable => hub,
            // This session's own hub. The alias it replaces is gone from under
            // that name; the hub it pointed at is still reachable under the
            // session it speaks for.
            _ => {
                let hub = Arc::new(self.new_hub());
                state.hubs.insert(session.to_string(), hub.clone());
                hub
            }
        };
        // What this hub speaks for, from the start: a hub is created for **this**
        // session, and it is bound to it. Without this the registry would only
        // know a hub's session after it moved — and a hub bound to one session
        // would still look adoptable by another, so `hub_for` would hand out a
        // hub already bound to somebody else.
        state
            .speaks_for
            .entry(hub.hub_id())
            .or_insert_with(|| session.to_string());
        state.current = Some(session.to_string());
        hub
    }

    /// A hub that reports its session moves to this registry.
    ///
    /// The report goes through a [`std::sync::Weak`] so the hub does not keep
    /// the registry alive: the registry holds the hubs.
    fn new_hub(&self) -> LiveViewHub {
        let state = Arc::downgrade(&self.state);
        LiveViewHub::with_mover(Arc::new(move |hub_id, sequence, previous, session| {
            let Some(state) = state.upgrade() else {
                return;
            };
            let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
            apply_move(&mut state, hub_id, sequence, previous, session);
        }))
    }

    /// The hub for `session`, if that session is known.
    ///
    /// An **alias** counts: a hub that moved leaves its old name behind, and
    /// the late events of that session — and a `/resume` naming it — must still
    /// find the hub that owns them. So this is "the hub that knows about this
    /// name", not "the hub that speaks for this session"; the latter is what
    /// [`Self::working_dir_of`] needs.
    pub fn existing(&self, session: &str) -> Option<Arc<LiveViewHub>> {
        self.lock().hubs.get(session).cloned()
    }

    /// The working directory of the session `session`, when it has one.
    ///
    /// A request that names a session is about **that** session, so it must be
    /// served from that session's directory — not from the daemon's current
    /// one, which may be another project's.
    ///
    /// Strict about aliases: a hub that moved to another session speaks for
    /// *that* session now, so its directory is not this name's. Loading a
    /// session from another project's directory gives it the wrong project.
    pub fn working_dir_of(&self, session: &str) -> Option<std::path::PathBuf> {
        // The hub is taken under this lock and the lock **released** before
        // its binding is read: reading it takes the hub's own lock, and the hub
        // calls back into this registry when it moves sessions — holding both
        // at once is the classic deadlock.
        let (hub, speaks) = {
            let state = self.lock();
            let hub = state.hubs.get(session)?.clone();
            let speaks = state.speaks_for.get(&hub.hub_id()).cloned();
            (hub, speaks)
        };
        if speaks.is_some_and(|speaks| speaks != session) {
            return None;
        }
        // The binding read **after** the lock is released can already name
        // another session — the hub moved in between. So the session the
        // binding now names is checked too: this name's directory is only this
        // name's while the hub still speaks for it.
        let binding = hub.binding().ok()?;
        if binding.session_id != session {
            return None;
        }
        Some(binding.working_dir)
    }

    /// The hub a binding belongs to.
    ///
    /// Found by the binding's **id**, not by the session name it carries: that
    /// id is the one the hub itself checks when it accepts an event (a mismatch
    /// is a stale event), so the hub that owns a binding is the one whose
    /// binding has that id. Looking the session name up would find an
    /// **alias** — a hub that has since moved to another session — and publish
    /// this runtime's events to it.
    ///
    /// A binding that names a session nobody has a hub for is refused rather
    /// than silently given a fresh hub: the runtime is live and publishing its
    /// events, so dropping them would leave the screen waiting for facts that
    /// were already sent.
    pub fn hub_of_binding(&self, binding: &LiveBinding) -> Result<Arc<LiveViewHub>, HubError> {
        // The hub that owns this binding, found by the binding's **hub id**:
        // the binding's own `id` counts from one *per hub*, so two hubs both
        // have a binding with id 1, and matching on it would route this
        // runtime's events to another session's hub.
        let hub = self
            .lock()
            .hubs
            .values()
            .find(|hub| hub.hub_id() == binding.hub_id)
            .cloned();
        match hub {
            Some(hub) => Ok(hub),
            // No hub with that id — the binding was never bound, or its hub is
            // gone. The name is all that is left to go on.
            None => self.existing(&binding.session_id).ok_or(HubError::Unbound),
        }
    }

    /// Make `session` the current one.
    pub fn set_current(&self, session: &str) {
        let mut state = self.lock();
        state.current = Some(session.to_string());
    }

    /// The hub holding a pending approval with this token.
    ///
    /// The token is the single-use credential of one approval request, so it
    /// names the request exactly — which is what makes it a safe way to find
    /// the hub that raised it. A request **id** would not: it is counted per
    /// runtime, so two sessions can hold the same number, and taking the first
    /// hub that has it would answer the wrong session's approval.
    pub fn hub_with_pending_approval(&self, token: &str) -> Option<Arc<LiveViewHub>> {
        let candidates: Vec<Arc<LiveViewHub>> = self.lock().hubs.values().cloned().collect();
        candidates
            .into_iter()
            .find(|hub| hub.has_pending_approval(token))
    }

    /// The hub of the session a request that names none is about.
    ///
    /// An empty hub when there is no current session: unbound, so the call
    /// answers `HubError::Unbound` — what the single hub answered before
    /// anything was bound.
    ///
    /// The empty hub is **shared**, not built per call: it carries a broadcast
    /// channel, and every request that names no session would otherwise
    /// allocate one and drop it.
    pub fn current(&self) -> Arc<LiveViewHub> {
        let state = self.lock();
        match state.current.as_ref().and_then(|id| state.hubs.get(id)) {
            Some(hub) => hub.clone(),
            None => unbound_hub(),
        }
    }

    /// Every hub this registry holds, each once.
    ///
    /// A hub that moved to another session is reachable under its old name and
    /// its new one, so the names are not the hubs: counting through them would
    /// count a runtime twice.
    pub fn distinct(&self) -> Vec<Arc<LiveViewHub>> {
        let mut hubs: Vec<Arc<LiveViewHub>> = Vec::new();
        for hub in self.lock().hubs.values() {
            if !hubs.iter().any(|seen| Arc::ptr_eq(seen, hub)) {
                hubs.push(hub.clone());
            }
        }
        hubs
    }

    /// The current session id, if there is one.
    pub fn current_session(&self) -> Option<String> {
        self.lock().current.clone()
    }

    /// Point `session` at `hub`, carrying "current" over from `previous`.
    ///
    /// A runtime that switches sessions keeps its hub — the hub's own binding
    /// changes to the new session, but the view (the pending requests, the
    /// event stream, the clients watching it) is the same one. So the new
    /// session has to reach that hub, and the old session id no longer means
    /// a runtime of its own.
    ///
    /// `previous` is the session the hub spoke for before the switch. If that
    /// was the current one, the new session is now — the runtime did not stop
    /// being the one this daemon is serving, it just moved to another
    /// conversation.
    pub fn attach_replacing(&self, previous: &str, session: &str, hub: Arc<LiveViewHub>) {
        let mut state = self.lock();
        // The session may already have a hub of its own. It keeps it: taking
        // the name would leave that hub **unreachable** — nothing would route
        // to it, and its snapshot would stay resident for as long as the daemon
        // runs, with no way to release it.
        let displaced = state
            .hubs
            .get(session)
            .filter(|other| other.hub_id() != hub.hub_id())
            .map(|other| other.hub_id());
        state.hubs.insert(session.to_string(), hub.clone());
        // What the hub speaks for is the new session now.
        state.speaks_for.insert(hub.hub_id(), session.to_string());
        if let Some(displaced) = displaced {
            // The hub that was there is not reachable under any name now, so
            // its bookkeeping goes with it — and it is not forgotten as a
            // session, because another name may still lead to it.
            state.speaks_for.remove(&displaced);
        }
        if state.current.as_deref() == Some(previous) {
            state.current = Some(session.to_string());
        }
    }

    /// Forget `session`: its hub and its current-ness go with it.
    ///
    /// The hub is dropped, so the runtime it held is released. **Every** entry
    /// naming that hub goes with it: a hub that changed sessions is registered
    /// under both its old and its new id, and leaving the old one behind would
    /// keep the session's snapshot resident for as long as the daemon runs —
    /// exactly the accumulation this registry exists to avoid.
    ///
    /// Returns whether there was anything to forget.
    pub fn forget(&self, session: &str) -> bool {
        let mut state = self.lock();
        let Some(hub) = state.hubs.remove(session) else {
            if state.current.as_deref() == Some(session) {
                state.current = None;
            }
            return false;
        };
        // The other names this hub answers to go with it.
        let hub_id = hub.hub_id();
        state.hubs.retain(|_, other| other.hub_id() != hub_id);
        state.speaks_for.remove(&hub_id);
        state.move_sequences.remove(&hub_id);
        // The current session may have been one of those other names: the hub
        // moved to another session, and `current` still named the old one.
        // Leaving it pointing at a session nobody has a hub for makes every
        // request that names no session `Unbound`.
        if state
            .current
            .as_deref()
            .is_some_and(|current| state.hubs.get(current).is_none())
        {
            state.current = None;
        }
        true
    }

    /// Forget the hub `hub` answers for, under every name it answers to.
    ///
    /// The same as [`Self::forget`] but named by the hub rather than by a
    /// session id — the caller that holds a runtime knows **which** hub it is,
    /// and the session id in its binding may be the one it was bound under
    /// rather than the one it is in now.
    pub fn forget_hub(&self, hub: &LiveViewHub) -> bool {
        let mut state = self.lock();
        let hub_id = hub.hub_id();
        let removed = state.hubs.values().any(|other| other.hub_id() == hub_id);
        state.hubs.retain(|_, other| other.hub_id() != hub_id);
        state.speaks_for.remove(&hub_id);
        state.move_sequences.remove(&hub_id);
        if state
            .current
            .as_deref()
            .is_some_and(|current| state.hubs.get(current).is_none())
        {
            state.current = None;
        }
        removed
    }

    /// The session ids this registry knows about.
    ///
    /// Only the tests read it — the daemon routes by session id, and a listing
    /// has no caller to answer to.
    #[cfg(test)]
    pub fn sessions(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.lock().hubs.keys().cloned().collect();
        ids.sort();
        ids
    }

    fn lock(&self) -> MutexGuard<'_, RegistryState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

impl Default for HubRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Apply a hub's move report to the registry.
///
/// Split out of the mover callback so the ordering rule can be tested
/// directly: a report **older** than the one already applied is ignored,
/// because the move is reported after the hub's lock is released, so two moves
/// can arrive out of order and applying the older one would route the session
/// back to where it came from.
fn apply_move(
    state: &mut RegistryState,
    hub_id: u64,
    sequence: u64,
    previous: &str,
    session: &str,
) {
    // The hub that moved is named by **its own id**: the old session name
    // may already point at a different hub by the time the report
    // arrives, and moving that one's mapping would be wrong.
    let Some(hub) = state
        .hubs
        .values()
        .find(|other| other.hub_id() == hub_id)
        .cloned()
    else {
        return;
    };
    let applied = state.move_sequences.get(&hub_id).copied().unwrap_or(0);
    if sequence < applied {
        return;
    }
    state.move_sequences.insert(hub_id, sequence);
    // The session the hub moved **from** keeps pointing at it: that entry
    // is an alias, and a late event carrying the old binding — or a
    // `/resume` naming it — must still find the hub that owns it.
    //
    // The session the hub moved **to** may already have a hub of its
    // own. It keeps it: this one is the newcomer, and taking the name
    // would leave that hub unreachable — its snapshot resident for as
    // long as the daemon runs, with no way to release it.
    if !state
        .hubs
        .get(session)
        .is_some_and(|other| other.hub_id() == hub_id)
    {
        state.hubs.insert(session.to_string(), hub.clone());
    }
    // What the hub speaks for is now the new session — the registry
    // knows it without asking the hub, which would mean taking the
    // hub's lock while holding this one.
    state.speaks_for.insert(hub_id, session.to_string());
    if state.current.as_deref() == Some(previous) {
        state.current = Some(session.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_coding::{
        CodingRuntimeHandle, DriverCommand, RuntimePhase, RuntimeStatus, RuntimeUnavailable,
    };
    use atomcode_kernel::message::SessionSnapshot;

    /// A control that records what it was told to do, and answers with a
    /// status the hub can read.
    #[derive(Clone)]
    struct FakeControl {
        status: Arc<Mutex<RuntimeStatus>>,
        commands: Arc<Mutex<Vec<DriverCommand>>>,
    }

    impl crate::live_hub::LiveRuntimeControl for FakeControl {
        fn status(&self) -> RuntimeStatus {
            *self.status.lock().unwrap()
        }

        fn dispatch(&self, command: DriverCommand) -> Result<(), RuntimeUnavailable> {
            self.commands.lock().unwrap().push(command);
            Ok(())
        }

        fn handle(&self) -> Option<CodingRuntimeHandle> {
            None
        }
    }

    fn control() -> (Arc<FakeControl>, Arc<Mutex<Vec<DriverCommand>>>) {
        let commands = Arc::new(Mutex::new(Vec::new()));
        (
            Arc::new(FakeControl {
                status: Arc::new(Mutex::new(RuntimeStatus {
                    generation: 1,
                    phase: RuntimePhase::Ready,
                })),
                commands: commands.clone(),
            }),
            commands,
        )
    }

    /// Bind a runtime to a session's hub, the way the daemon does.
    fn bind(
        registry: &HubRegistry,
        session: &str,
        control: Arc<dyn crate::live_hub::LiveRuntimeControl>,
    ) -> LiveBinding {
        registry
            .hub_for(session)
            .bind_with_provider(
                session,
                std::path::PathBuf::from("/work"),
                "p",
                "f",
                SessionSnapshot::new(Vec::new()),
                control,
            )
            .expect("binds")
    }

    #[test]
    fn a_session_gets_its_own_hub() {
        let registry = HubRegistry::new();
        let first = registry.hub_for("a");
        let second = registry.hub_for("b");
        assert!(!Arc::ptr_eq(&first, &second));
        assert!(Arc::ptr_eq(&first, &registry.hub_for("a")));
    }

    #[test]
    fn a_new_session_becomes_the_current_one() {
        let registry = HubRegistry::new();
        registry.hub_for("a");
        assert_eq!(registry.current_session().as_deref(), Some("a"));
        registry.hub_for("b");
        assert_eq!(registry.current_session().as_deref(), Some("b"));
    }

    /// A hub that moves to another session takes the new session with it.
    ///
    /// The registry routes by session id, so a hub whose binding moved and
    /// stayed in the registry under the old id left every request about the new
    /// session `Unbound` — the runtime was fine, the routing was not.
    #[test]
    fn a_hub_that_moves_takes_the_new_session_with_it() {
        let registry = HubRegistry::new();
        let hub = registry.hub_for("a");
        let (control, _commands) = control();
        let binding = bind(&registry, "a", control);

        // The hub's binding moves — as it does on resume, fork, fresh, or a
        // `SessionChanged` event.
        hub.replace_snapshot(
            &binding,
            "b".into(),
            std::path::PathBuf::from("/work"),
            SessionSnapshot::new(Vec::new()),
        )
        .expect("the hub accepts the new session");

        assert!(
            registry.existing("b").is_some(),
            "the session the hub now speaks for must reach that hub"
        );
        assert!(
            Arc::ptr_eq(&registry.existing("b").expect("b has a hub"), &hub),
            "and it must be the same hub, not a fresh one"
        );
        assert_eq!(
            registry.current_session().as_deref(),
            Some("b"),
            "the daemon is still serving this runtime, under its new name"
        );
    }

    /// An alias still finds the hub that owns the old session.
    ///
    /// A hub that moved leaves its old name behind, so the late events of that
    /// session — and a `/resume` naming it — must still find the hub that owns
    /// them. Strictness belongs to the directory lookup, not here: a hub that
    /// speaks for another session is still the hub that *knows* this name.
    ///
    /// What must not happen is a **new** runtime for the old session taking
    /// that hub over: `hub_for` gives the old session its own.
    #[test]
    fn an_alias_still_finds_the_hub_that_knows_it() {
        let registry = HubRegistry::new();
        let hub = registry.hub_for("a");
        let (control, _commands) = control();
        let binding = bind(&registry, "a", control);
        hub.replace_snapshot(
            &binding,
            "b".into(),
            std::path::PathBuf::from("/work"),
            SessionSnapshot::new(Vec::new()),
        )
        .expect("the hub accepts the new session");

        assert!(
            registry.existing("a").is_some(),
            "the old name must still reach the hub that owns it"
        );
        assert!(
            !Arc::ptr_eq(&registry.hub_for("a"), &hub),
            "and a new runtime for the old session gets its own hub"
        );
        assert!(
            registry.working_dir_of("a").is_none(),
            "but the old name is not a place to load a session from any more"
        );
    }

    /// Forgetting a hub frees every name it answered to.
    #[test]
    fn forgetting_a_hub_frees_every_name_it_answered_to() {
        let registry = HubRegistry::new();
        let hub = registry.hub_for("a");
        let (control, _commands) = control();
        let binding = bind(&registry, "a", control);
        hub.replace_snapshot(
            &binding,
            "b".into(),
            std::path::PathBuf::from("/work"),
            SessionSnapshot::new(Vec::new()),
        )
        .expect("the hub accepts the new session");
        assert!(registry.existing("b").is_some());

        assert!(registry.forget_hub(&hub));
        assert!(
            registry.existing("b").is_none(),
            "the hub is gone under every name"
        );
        assert!(
            registry.current_session().is_none(),
            "and the daemon is no longer serving a session that has no hub"
        );
    }

    /// Pointing the new session at the hub is what the registry does for
    /// itself; the hub says so too, and then it does not have to be told.
    #[test]
    fn attaching_a_replacing_session_points_the_new_name_at_the_same_hub() {
        let registry = HubRegistry::new();
        let hub = registry.hub_for("a");
        let (control, _commands) = control();
        let binding = bind(&registry, "a", control);
        registry.set_current("a");

        // The runtime moved to another session; the hub stays, and the new
        // session has to reach it.
        registry.attach_replacing("a", "b", hub.clone());

        assert!(
            Arc::ptr_eq(&registry.existing("b").expect("b has a hub"), &hub),
            "the new session reaches the same hub"
        );
        assert_eq!(
            registry.current_session().as_deref(),
            Some("b"),
            "the daemon is still serving this runtime, under its new name"
        );
        assert_eq!(
            binding.session_id, "a",
            "the binding the hub holds is the one it was bound under"
        );
    }

    #[test]
    fn the_current_hub_is_the_current_session_s_hub() {
        let registry = HubRegistry::new();
        let hub = registry.hub_for("a");
        assert!(Arc::ptr_eq(&hub, &registry.current()));
    }

    #[test]
    fn a_request_that_names_no_session_gets_an_unbound_hub() {
        let registry = HubRegistry::new();
        // Nothing has been started, so there is no current session.
        assert_eq!(registry.current_session(), None);
        // The hub answers as an unbound one rather than panicking.
        assert!(matches!(
            registry.current().binding(),
            Err(HubError::Unbound)
        ));
    }

    #[test]
    fn a_binding_routes_to_its_session_s_hub() {
        let registry = HubRegistry::new();
        let hub = registry.hub_for("session-a");
        // The binding carries the **hub's own** id — not a made-up one. A
        // binding's `id` counts from one per hub, so two hubs both have a
        // binding with id 1; only the hub id says which hub owns it. With a
        // made-up id this test would fall through to the name-based fallback
        // and never cover the lookup the routing actually uses.
        let binding = LiveBinding {
            hub_id: hub.hub_id(),
            id: 1,
            generation: 1,
            session_id: "session-a".into(),
            working_dir: std::path::PathBuf::from("/work"),
            provider: "p".into(),
            provider_fingerprint: "f".into(),
        };
        let routed = registry.hub_of_binding(&binding).expect("routes");
        assert!(Arc::ptr_eq(&hub, &routed));
    }

    #[test]
    fn a_binding_routes_to_its_own_hub_and_not_to_another_sessions() {
        let registry = HubRegistry::new();
        let mine = registry.hub_for("session-a");
        let other = registry.hub_for("session-b");
        // A binding that names one session, with another hub's id: the hub it
        // belongs to is the one its `hub_id` says — not the one its name says,
        // and not the first one that happens to match.
        let binding = LiveBinding {
            hub_id: mine.hub_id(),
            id: 1,
            generation: 1,
            session_id: "session-b".into(),
            working_dir: std::path::PathBuf::from("/work"),
            provider: "p".into(),
            provider_fingerprint: "f".into(),
        };
        let routed = registry.hub_of_binding(&binding).expect("routes");
        assert!(
            Arc::ptr_eq(&mine, &routed),
            "the binding's own hub answers for it, not the hub named by its session"
        );
        assert!(!Arc::ptr_eq(&other, &routed));
    }

    #[test]
    fn a_binding_for_an_unknown_session_is_refused() {
        let registry = HubRegistry::new();
        let binding = LiveBinding {
            hub_id: 1,
            id: 1,
            generation: 1,
            session_id: "never-started".into(),
            working_dir: std::path::PathBuf::from("/work"),
            provider: "p".into(),
            provider_fingerprint: "f".into(),
        };
        assert!(matches!(
            registry.hub_of_binding(&binding),
            Err(HubError::Unbound)
        ));
    }

    #[test]
    fn forgetting_a_session_drops_its_hub() {
        let registry = HubRegistry::new();
        registry.hub_for("a");
        assert!(registry.forget("a"));
        assert!(!registry.forget("a"));
        // `LiveViewHub` is not `Debug`, so the presence is asked rather than
        // compared: `Option<Arc<..>>` would need it to print.
        assert!(registry.existing("a").is_none());
        assert_eq!(registry.current_session(), None);
    }

    #[test]
    fn forgetting_a_session_that_is_not_current_leaves_the_current_one() {
        let registry = HubRegistry::new();
        registry.hub_for("a");
        registry.hub_for("b");
        registry.forget("a");
        assert_eq!(registry.current_session().as_deref(), Some("b"));
    }

    #[test]
    fn the_sessions_are_listed_in_order() {
        let registry = HubRegistry::new();
        registry.hub_for("c");
        registry.hub_for("a");
        registry.hub_for("b");
        assert_eq!(registry.sessions(), vec!["a", "b", "c"]);
    }

    /// The point of the registry: two sessions are live at once and neither
    /// disturbs the other. A second window on another project must not stop
    /// the first one's turn, and must not see its state.
    #[test]
    fn two_sessions_are_live_at_once_without_disturbing_each_other() {
        let registry = HubRegistry::new();
        let (control_a, _commands_a) = control();
        let (control_b, _commands_b) = control();
        let binding_a = bind(&registry, "session-a", control_a);
        let binding_b = bind(&registry, "session-b", control_b);

        // Each session's hub speaks for its own runtime.
        assert_eq!(
            registry
                .existing("session-a")
                .unwrap()
                .binding()
                .unwrap()
                .id,
            binding_a.id
        );
        assert_eq!(
            registry
                .existing("session-b")
                .unwrap()
                .binding()
                .unwrap()
                .id,
            binding_b.id
        );

        // The current session is the one last named — and asking for the other
        // one does not change what the first one's hub says.
        assert_eq!(registry.current_session().as_deref(), Some("session-b"));
        assert_eq!(
            registry
                .existing("session-a")
                .unwrap()
                .binding()
                .unwrap()
                .session_id,
            "session-a"
        );
    }

    /// A command sent to one session's hub reaches that session's runtime and
    /// not the other's.
    #[test]
    fn a_command_reaches_only_the_session_it_was_sent_to() {
        let registry = HubRegistry::new();
        let (control_a, commands_a) = control();
        let (control_b, commands_b) = control();
        bind(&registry, "session-a", control_a);
        bind(&registry, "session-b", control_b);

        let hub_a = registry.existing("session-a").unwrap();
        hub_a.dispatch(DriverCommand::StopGoal).expect("dispatches");

        assert_eq!(commands_a.lock().unwrap().len(), 1);
        assert_eq!(
            commands_b.lock().unwrap().len(),
            0,
            "the other session's runtime must not be touched"
        );
    }

    /// A request that names no session is about the current one — and only
    /// that one's runtime hears it.
    #[test]
    fn a_request_that_names_no_session_reaches_the_current_one() {
        let registry = HubRegistry::new();
        let (control_a, commands_a) = control();
        let (control_b, commands_b) = control();
        bind(&registry, "session-a", control_a);
        bind(&registry, "session-b", control_b);

        registry
            .current()
            .dispatch(DriverCommand::StopGoal)
            .expect("dispatches");

        assert_eq!(commands_b.lock().unwrap().len(), 1);
        assert_eq!(
            commands_a.lock().unwrap().len(),
            0,
            "the session that is not current must not be touched"
        );
    }

    /// A move report that is older than the one already applied is dropped.
    ///
    /// The move is reported after the hub's lock is released, so two moves can
    /// reach the registry out of order. Applying the older one would route the
    /// session back to where it came from — the hub would speak for a session
    /// it left.
    #[test]
    fn an_older_move_report_is_dropped() {
        let registry = HubRegistry::new();
        let hub = registry.hub_for("a");
        let hub_id = hub.hub_id();

        {
            let mut state = registry.lock();
            apply_move(&mut state, hub_id, 5, "a", "b");
        }
        assert_eq!(
            registry.current_session().as_deref(),
            Some("b"),
            "the newer move must be applied"
        );

        {
            let mut state = registry.lock();
            apply_move(&mut state, hub_id, 3, "b", "a");
        }
        assert_eq!(
            registry.current_session().as_deref(),
            Some("b"),
            "an older report must not route the session back"
        );
        assert_eq!(
            registry.lock().speaks_for.get(&hub_id).map(String::as_str),
            Some("b"),
            "an older report must not change what the hub speaks for"
        );
    }

    /// A move report that is newer than the one already applied is applied.
    ///
    /// The guard must not drop every later report — only the ones that arrive
    /// out of order.
    #[test]
    fn a_newer_move_report_is_applied() {
        let registry = HubRegistry::new();
        let hub = registry.hub_for("a");
        let hub_id = hub.hub_id();

        {
            let mut state = registry.lock();
            apply_move(&mut state, hub_id, 3, "a", "b");
        }
        {
            let mut state = registry.lock();
            apply_move(&mut state, hub_id, 7, "b", "c");
        }

        assert_eq!(
            registry.current_session().as_deref(),
            Some("c"),
            "the newer report must take effect"
        );
        assert_eq!(
            registry.lock().speaks_for.get(&hub_id).map(String::as_str),
            Some("c")
        );
        assert!(
            registry.existing("c").is_some(),
            "the session the hub moved to must reach that hub"
        );
    }
}
