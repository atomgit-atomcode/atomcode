//! `session-store`: the session's log, kept in the session store.
//!
//! A session's one authority is its event log (`docs/adr/0024`), and the store
//! that keeps it is the product's `SessionManager` — the same project buckets,
//! catalog, leases, rename and delete sessions always had. This row is the
//! `session-persistence` seam over it, for the one session the runtime opened
//! and holds the lease on.
//!
//! Every committed fact of that session is appended as it is committed, inline,
//! before the commit returns: an agent rebuilt a moment later replays the log,
//! and a fact still in a queue would be a fact it never sees. Streamed chunks are
//! the store's to skip.
//!
//! A write that fails stops the session. A log with a hole in it replays into a
//! conversation that never happened, so the first failure is final: nothing
//! after it is appended, the turn in flight is cancelled, and the runtime is
//! told — it fails closed when the turn ends, the way it does for every other
//! uncertain commit.
//!
//! What the session delegates is kept too (`docs/adr/0024` §11, §12): a team
//! member's and a `task` child's log is a session of its own in the same
//! bucket, stored under [`storage_id`] with its parent in its index — so no
//! catalog lists it — and written under a lease of its own, taken when the
//! agent is created and let go when it is removed. One whose log cannot be kept
//! does not run: its creation is refused. A failed write stops that agent, not
//! the session it was delegated from.

use atomcode_config::i18n::{t, Msg};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use atomcode_capabilities::session::events::storage_id;
use atomcode_capabilities::session::snapshot::SnapshotPersistenceStatus;
use atomcode_capabilities::session::{SessionLease, SessionManager, SessionMeta, StorageOwner};
use atomcode_harness::agent::{Agent, AgentStatus};
use atomcode_harness::events::{
    AgentChange, AgentCreated, AgentInfo, AgentRemoved, SessionEventCommitted,
};
use atomcode_harness::seams::{AgentsSvc, SessionPersistence, SessionPersistenceSvc};
use atomcode_harness::session::{Committed, LoggedEvent, SessionEvent, SessionHeader};
use atomcode_plexus::{Context, Plugin};
use serde_json::Value;

/// The facts opening a session read, taken by the first agent that replays them.
pub(crate) type OpenedLogSlot =
    Arc<Mutex<Option<atomcode_capabilities::session::events::OpenedLog>>>;

/// The session the runtime opened, and what writing it needs.
#[derive(Clone)]
pub struct StoredSession {
    pub store: Arc<SessionManager>,
    pub lease: SessionLease,
    /// Where a failed write is reported, so the runtime stops.
    pub status: Option<SnapshotPersistenceStatus>,
    pub(crate) opened_log: OpenedLogSlot,
}

pub(crate) struct Store {
    last_extension: Mutex<Option<String>>,
    session: StoredSession,
    /// Set by the first write that failed. Nothing is appended after it.
    broken: AtomicBool,
    /// The delegated agents' sessions this runtime keeps, by session id.
    delegated: Mutex<HashMap<String, Delegated>>,
}

/// Takes a title that came back after the tree had ended. It holds the store
/// and not the lease: whoever opens or deletes the session next finds it free.
struct LateTitles(Arc<SessionManager>);

impl atomcode_harness::seams::LateTitles for LateTitles {
    fn keep(&self, session: &str, title: &str, asked_at: u64) {
        let id = storage_id(session);
        let fits = self.0.load_events(&id).is_ok_and(|events| {
            atomcode_harness::session::first_title_still_fits(&events, asked_at)
        });
        // Best effort, like the title itself: the next prompt asks again.
        if fits {
            if let Err(error) = self.0.name_late(&id, title) {
                tracing::debug!(%error, "a title that came late was not kept");
            }
        }
    }
}

struct Delegated {
    last_extension: Option<String>,
    agent_id: atomcode_harness::agent::AgentId,
    lease: SessionLease,
    /// Set by the first write that failed, as for the session's own.
    broken: bool,
    /// A `task` child has no restored future: once its one turn is over its
    /// hidden log is reclaimed. A team member's log is kept so a resumed lead
    /// can bring it back or inspect its final result.
    kind: DelegatedKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DelegatedKind {
    Task,
    Member,
}

impl atomcode_plexus::ServiceKey for Store {
    const NAME: &'static str = "extension-journal";
    const MODE: atomcode_plexus::SeamMode = atomcode_plexus::SeamMode::Core;
    const TITLE: &'static str = "Native extension fact commit acknowledgements";
    type Face = Self;
}

fn last_extension_in(events: &[LoggedEvent]) -> Option<&String> {
    events.iter().rev().find_map(|e| match &e.event {
        atomcode_kernel::session::SessionEvent::ExtensionFact { fact_id, .. } => Some(fact_id),
        _ => None,
    })
}

impl Store {
    pub(crate) fn confirmed(&self, session: &str, id: &str) -> bool {
        if self.holds(session) {
            return !self.broken.load(Ordering::SeqCst)
                && self.last_extension.lock().unwrap().as_deref() == Some(id);
        }
        self.delegated
            .lock()
            .unwrap()
            .get(session)
            .is_some_and(|member| !member.broken && member.last_extension.as_deref() == Some(id))
    }

    fn id(&self) -> &str {
        self.session.lease.id()
    }

    fn holds(&self, session_id: &str) -> bool {
        session_id == self.id()
    }

    /// Take the lease on a delegated agent's session and create its log, unless
    /// it is being resumed from the one it has.
    fn keep(&self, agent: &Agent) -> Result<(), String> {
        let store = &self.session.store;
        let header = agent.session().header().clone();
        let id = store
            .resolve_storage_id(&header.id)
            .map_err(|e| e.to_string())?;
        let lease = store.acquire_lease(&id).map_err(|e| {
            let held_here = self.delegated.lock().expect("delegated sessions poisoned")
                .contains_key(&header.id);
            tracing::warn!(runtime_session = self.id(), member_session = %header.id,
                storage_id = %id, agent_id = agent.id(), process_id = std::process::id(),
                held_by_this_store = held_here, error = %e, "member session lease acquisition failed");
            format!("{e} (pid={}, parent={}, member={}, held_by_this_store={held_here})",
                std::process::id(), self.id(), header.id)
        })?;
        tracing::debug!(runtime_session = self.id(), member_session = %header.id,
            agent_id = agent.id(), "member session lease acquired");
        // Recheck after taking the lease, before recovery can append facts.
        if store
            .resolve_storage_id(&header.id)
            .map_err(|e| e.to_string())?
            != id
        {
            return Err(t(Msg::RunSessionChangedWhileAcquiringLease {
                id: &header.id.to_string(),
            })
            .into_owned());
        }
        if !store.is_event_session(&id) {
            let working_dir = store
                .read_meta(self.id())
                .map(|meta| meta.working_dir)
                .ok()
                .or_else(|| header.cwd.clone())
                .unwrap_or_default();
            let created = i64::try_from(header.created_at).unwrap_or(i64::MAX);
            let mut meta = SessionMeta::new(&id, working_dir, created);
            meta.owner = StorageOwner::Native;
            meta.parent = header.parent.clone();
            if let Some(member) = &header.member {
                meta.name = member.name.clone();
            }
            store
                .create_event_session(&lease, &header, &meta)
                .map_err(|e| e.to_string())?;
        } else if let Some(summary) = store
            .recover_interrupted_turn(&lease)
            .map_err(|e| e.to_string())?
        {
            // AgentCreated runs before a restored member can execute. Its
            // lease has just been acquired; refresh the seed from the log so
            // the next commit uses the sequence after the recovery facts.
            let events = store.load_events(&id).map_err(|e| e.to_string())?;
            agent.session().restore(events);
            let name = header.member.as_ref().map_or(&header.id, |m| &m.name);
            self.warn(format!("{name}: {summary}"));
        }
        self.delegated
            .lock()
            .expect("delegated sessions poisoned")
            .insert(
                header.id,
                Delegated {
                    last_extension: None,
                    agent_id: agent.id(),
                    lease,
                    broken: false,
                    kind: if header.member.is_some() {
                        DelegatedKind::Member
                    } else {
                        DelegatedKind::Task
                    },
                },
            );
        Ok(())
    }

    fn release(&self, removed: &AgentChange) {
        let mut held = self.delegated.lock().expect("delegated sessions poisoned");
        let Some(kept) = held.get(&removed.session) else {
            return;
        };
        if kept.agent_id != removed.id {
            return;
        }
        let kept = held
            .remove(&removed.session)
            .expect("delegated session vanished while held");
        drop(held);
        tracing::debug!(runtime_session = self.id(), member_session = %removed.session,
            agent_id = removed.id, "member removed; stored session lease released");
        self.reclaim(removed, &kept);
    }

    /// Give back what a removed delegated agent will never need again: a
    /// `task` child whose one turn finished is never restored, so its hidden log
    /// is reclaimed here. A team member's log is kept — resuming the lead brings
    /// a member it did not stop back, and even a stopped one stays readable —
    /// and `/gc` reclaims idle delegated sessions on their age. A child removed
    /// mid-turn is kept so the work it had done stays readable.
    fn reclaim(&self, removed: &AgentChange, kept: &Delegated) {
        let storage_id = kept.lease.id();
        let reclaimable = match kept.kind {
            DelegatedKind::Task => {
                !kept.broken
                    && removed.status == AgentStatus::Idle
                    && self.log_ended(storage_id).unwrap_or(false)
            }
            DelegatedKind::Member => false,
        };
        if !reclaimable {
            return;
        }
        match self.session.store.delete(&kept.lease) {
            Ok(()) => {
                tracing::debug!(runtime_session = self.id(), member_session = %removed.session,
                agent_id = removed.id, "delegated session reclaimed")
            }
            Err(error) => {
                tracing::warn!(runtime_session = self.id(), member_session = %removed.session,
                agent_id = removed.id, %error, "could not reclaim a delegated session")
            }
        }
    }

    fn log_ended(&self, storage_id: &str) -> Result<bool, String> {
        let events = self
            .session
            .store
            .load_events(storage_id)
            .map_err(|e| e.to_string())?;
        // A completed earlier turn is not proof that the last turn finished.
        Ok(events
            .iter()
            .rev()
            .find_map(|logged| match logged.event {
                SessionEvent::TurnEnd { .. } | SessionEvent::Stopped { .. } => Some(true),
                SessionEvent::TurnStart { .. } => Some(false),
                _ => None,
            })
            .unwrap_or(false))
    }

    /// Append to a delegated agent's session under its lease. `None` when this
    /// runtime keeps no such session.
    fn append_delegated(
        &self,
        session_id: &str,
        events: &[LoggedEvent],
    ) -> Option<Result<(), String>> {
        let mut delegated = self.delegated.lock().expect("delegated sessions poisoned");
        let kept = delegated.get_mut(session_id)?;
        if kept.broken {
            return Some(Err(t(Msg::RunSessionEarlierWriteFailedNothingMore {
                session_id: &session_id.to_string(),
            })
            .into_owned()));
        }
        Some(
            self.session
                .store
                .append_events(&kept.lease, events)
                .map(|()| {
                    if let Some(id) = last_extension_in(events) {
                        kept.last_extension = Some(id.clone());
                    }
                })
                .map_err(|error| {
                    kept.broken = true;
                    t(Msg::RunSessionWritingLogFailed {
                        session_id: &session_id.to_string(),
                        error: &error.to_string(),
                    })
                    .into_owned()
                }),
        )
    }

    /// Tell the person something about a session this store could not keep —
    /// a member's log, say — through the runtime's warning channel, which every
    /// front end renders. Not stderr: a full-screen front end is holding it.
    fn warn(&self, message: String) {
        if let Some(status) = &self.session.status {
            status.report_auxiliary_warning(format!("session-store: {message}"));
        }
    }

    fn append_now(&self, events: &[LoggedEvent]) -> Result<(), String> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(t(Msg::RunSessionEarlierWriteFailedNothingMore2 {
                id: &self.id().to_string(),
            })
            .into_owned());
        }
        self.session
            .store
            .append_events(&self.session.lease, events)
            .map(|()| {
                if let Some(id) = last_extension_in(events) {
                    *self.last_extension.lock().unwrap() = Some(id.clone());
                }
            })
            .map_err(|error| {
                self.broken.store(true, Ordering::SeqCst);
                let message = t(Msg::RunSessionWritingLogFailed2 {
                    id: &self.id().to_string(),
                    error: &error.to_string(),
                })
                .into_owned();
                if let Some(status) = &self.session.status {
                    status.report_uncertain_commit(message.clone());
                }
                message
            })
    }
}

#[async_trait]
impl SessionPersistence for Store {
    fn location(&self, session_id: &str) -> Option<String> {
        self.session
            .store
            .events_path(&self.session.store.resolve_storage_id(session_id).ok()?)
            .ok()
            .map(|path| path.display().to_string())
    }

    fn late_titles(&self) -> Option<Arc<dyn atomcode_harness::seams::LateTitles>> {
        Some(Arc::new(LateTitles(self.session.store.clone())))
    }

    /// The runtime created the session's log, header and all, when it opened
    /// it; an agent that exists before the session is published writes nothing.
    async fn begin(&self, _header: &SessionHeader) -> Result<(), String> {
        Ok(())
    }

    async fn header(&self, session_id: &str) -> Result<Option<SessionHeader>, String> {
        let session_id = &self
            .session
            .store
            .resolve_storage_id(session_id)
            .map_err(|e| e.to_string())?;
        if !self.session.store.is_event_session(session_id) {
            return Ok(None);
        }
        self.session
            .store
            .read_event_header(session_id)
            .map(Some)
            .map_err(|error| error.to_string())
    }

    async fn append(&self, session_id: &str, events: &[LoggedEvent]) -> Result<(), String> {
        if self.holds(session_id) {
            return self.append_now(events);
        }
        self.append_delegated(session_id, events)
            .unwrap_or_else(|| {
                Err(t(Msg::RunSessionRuntimeHoldsNoLease {
                    session_id: &session_id.to_string(),
                })
                .into_owned())
            })
    }

    /// A session not published yet has nothing stored. One that has an index
    /// and no log is half a session, and says so.
    async fn load(&self, session_id: &str) -> Result<Vec<LoggedEvent>, String> {
        let session_id = &self
            .session
            .store
            .resolve_storage_id(session_id)
            .map_err(|e| e.to_string())?;
        if !self.session.store.is_event_session(session_id) {
            return Ok(Vec::new());
        }
        if self.holds(session_id) {
            let opened = self
                .session
                .opened_log
                .lock()
                .expect("opened log poisoned")
                .take();
            if let Some(events) =
                opened.and_then(|opened| self.session.store.still_current(session_id, opened))
            {
                return Ok(events);
            }
        }
        self.session
            .store
            .load_events(session_id)
            .map_err(|error| error.to_string())
    }

    async fn list(&self) -> Result<Vec<String>, String> {
        let mut sessions = self.session.store.list();
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(sessions
            .into_iter()
            .map(|meta| meta.id)
            .filter(|id| self.session.store.is_event_session(id))
            .collect())
    }

    async fn in_use(&self, session_id: &str) -> bool {
        let store = &self.session.store;
        store
            .resolve_storage_id(session_id)
            .and_then(|id| store.lease_is_held(&id))
            .unwrap_or(false)
    }

    async fn children(&self, parent: &str) -> Result<Vec<SessionHeader>, String> {
        let store = &self.session.store;
        Ok(store
            .children(parent)
            .into_iter()
            .filter(|meta| store.is_event_session(&meta.id))
            .filter_map(|meta| {
                let header = store.read_event_header(&meta.id).ok()?;
                (header.parent.as_deref() == Some(parent)
                    && store.resolve_storage_id(&header.id).ok()? == meta.id)
                    .then_some(header)
            })
            .collect())
    }
}

/// See the module docs.
pub(crate) struct SessionStorePlugin(pub(crate) StoredSession);

#[async_trait]
impl Plugin for SessionStorePlugin {
    fn name(&self) -> &'static str {
        "session-store"
    }
    fn uses(&self) -> &'static [&'static str] {
        &["agents"]
    }
    fn provides(&self) -> &'static [&'static str] {
        &[
            "session-persistence",
            "display-input-images",
            "extension-journal",
        ]
    }
    fn description(&self) -> &'static str {
        "append the runtime's session's committed facts to its log in the session store"
    }

    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let display = Arc::new(crate::display_images::DisplayInputs::default());
        let _ = ctx
            .provide::<crate::display_images::DisplayInputs>(display.clone())
            .map_err(|e| e.to_string())?;
        let claimed = display.clone();
        let claimed_ctx = ctx.clone();
        let claimed_session = self.0.lease.id().to_string();
        let _ = ctx.on_emit::<atomcode_harness::events::InputClaimed>(
            move |input: &atomcode_harness::events::ClaimedInput| {
                if claimed_ctx
                    .service::<AgentsSvc>()
                    .and_then(|agents| agents.get(input.agent))
                    .is_some_and(|agent| storage_id(agent.session_id()) == claimed_session)
                {
                    claimed.claim(&input.receipt, input.turn);
                }
            },
        );
        let withdrawn = display.clone();
        let withdrawn_ctx = ctx.clone();
        let withdrawn_session = self.0.lease.id().to_string();
        let _ = ctx.on_emit::<atomcode_harness::events::InputWithdrawn>(
            move |input: &atomcode_harness::events::ClaimedInput| {
                if withdrawn_ctx
                    .service::<AgentsSvc>()
                    .and_then(|agents| agents.get(input.agent))
                    .is_some_and(|agent| storage_id(agent.session_id()) == withdrawn_session)
                {
                    withdrawn.withdraw(&input.receipt);
                }
            },
        );
        let store = Arc::new(Store {
            last_extension: Default::default(),
            session: self.0.clone(),
            broken: AtomicBool::new(false),
            delegated: Mutex::new(HashMap::new()),
        });
        let _ = ctx
            .provide::<Store>(store.clone())
            .map_err(|e| e.to_string())?;
        let _ = ctx
            .provide::<SessionPersistenceSvc>(store.clone())
            .map_err(|e| e.to_string())?;

        // Inline, as for the session's own log: the header is on disk before the
        // agent's first fact, and the lease is held before it can run.
        let created_ctx = ctx.clone();
        let created_store = store.clone();
        let _ = ctx.on_emit::<AgentCreated>(move |created: &AgentInfo| {
            let Some(agent) = created_ctx
                .service::<AgentsSvc>()
                .and_then(|agents| agents.get(created.id))
            else {
                return;
            };
            if agent.parent().is_none() || !agent.persist() {
                return;
            }
            if let Err(e) = created_store.keep(&agent) {
                created_store.warn(
                    t(Msg::RunSessionLogCannotKeptNotRun {
                        session_id: &agent.session_id().to_string(),
                        error: &e.to_string(),
                    })
                    .into_owned(),
                );
                agent.reject_creation(e);
            }
        });
        let removed_store = store.clone();
        let _ = ctx.on_emit::<AgentRemoved>(move |removed: &AgentChange| {
            removed_store.release(removed);
        });

        let agents_ctx = ctx.clone();
        let _ = ctx.on_emit::<SessionEventCommitted>(move |committed: &Committed| {
            let Some(agent) = agents_ctx
                .service::<AgentsSvc>()
                .and_then(|agents| agents.by_session(&committed.session))
            else {
                return;
            };
            if !agent.persist() {
                return;
            }
            if !store.holds(&committed.session) {
                if agent.parent().is_none() {
                    return;
                }
                let written = store.append_delegated(
                    &committed.session,
                    std::slice::from_ref(&committed.logged()),
                );
                match written {
                    Some(Ok(())) => {}
                    Some(Err(e)) => {
                        store.warn(
                            t(Msg::RunStopping {
                                error: &e.to_string(),
                            })
                            .into_owned(),
                        );
                        agent.cancel();
                    }
                    // Its log could not be kept when it was created.
                    None => agent.cancel(),
                }
                return;
            }
            // A failed write is already reported as an uncertain commit by
            // `append_now`, which the runtime turns into its fail-closed stop.
            if store
                .append_now(std::slice::from_ref(&committed.logged()))
                .is_err()
            {
                agent.cancel();
            } else {
                match &committed.event {
                    atomcode_harness::session::SessionEvent::UserMessage { turn, text, .. } => {
                        let images = display.take(*turn, text);
                        if let Err(error) = store.session.store.write_display_images(
                            &store.session.lease,
                            committed.seq,
                            text,
                            images,
                        ) {
                            store.warn(
                                t(Msg::RunOriginalImagesNotKeptDisplay {
                                    error: &error.to_string(),
                                })
                                .into_owned(),
                            );
                        }
                    }
                    atomcode_harness::session::SessionEvent::TurnEnd { turn, .. } => {
                        display.finish(*turn)
                    }
                    _ => {}
                }
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod lease_owner_tests {
    use super::*;

    fn leased_sessions() -> (tempfile::TempDir, Arc<SessionManager>, Store) {
        let dir = tempfile::tempdir().unwrap();
        let dirs =
            atomcode_capabilities::ProductDirs::new(dir.path().join("state"), ".test-product");
        let manager = Arc::new(SessionManager::for_project(dir.path(), &dirs));
        let store = Store {
            last_extension: Default::default(),
            session: StoredSession {
                lease: manager.acquire_lease("lead").unwrap(),
                store: manager.clone(),
                status: None,
                opened_log: Default::default(),
            },
            broken: AtomicBool::new(false),
            delegated: Mutex::new(HashMap::from([(
                "lead/member".into(),
                Delegated {
                    last_extension: None,
                    agent_id: 2,
                    lease: manager.acquire_lease(&storage_id("lead/member")).unwrap(),
                    broken: false,
                    kind: DelegatedKind::Task,
                },
            )])),
        };
        (dir, manager, store)
    }

    #[test]
    fn lead_and_member_confirm_only_facts_written_under_their_own_lease() {
        let (_dir, manager, store) = leased_sessions();
        let member = "lead/member";
        let leases = store.delegated.lock().unwrap();
        for (agent, lease) in [
            ("lead", &store.session.lease),
            (member, &leases[member].lease),
        ] {
            let mut header = SessionHeader::new(agent);
            if agent == member {
                header.parent = Some("lead".into());
            }
            let mut meta = SessionMeta::new(lease.id(), "", 0);
            meta.owner = StorageOwner::Native;
            meta.parent.clone_from(&header.parent);
            manager.create_event_session(lease, &header, &meta).unwrap();
        }
        drop(leases);
        let fact = |agent: &str, id: &str| LoggedEvent {
            seq: 1,
            at: 1,
            event: atomcode_kernel::session::SessionEvent::ExtensionFact {
                turn: 0,
                ns: "dsh".into(),
                agent: agent.into(),
                fact_id: id.into(),
                origin: Value::Null,
                event_type: "test".into(),
                data: Value::Null,
            },
        };
        let lead_event = [fact("lead", "one")];
        let member_event = [fact(member, "two")];
        std::thread::scope(|threads| {
            threads.spawn(|| store.append_now(&lead_event).unwrap());
            threads.spawn(|| {
                store
                    .append_delegated(member, &member_event)
                    .unwrap()
                    .unwrap()
            });
        });
        assert!(store.confirmed("lead", "one"));
        assert!(store.confirmed(member, "two"));
        assert!(!store.confirmed(member, "one"));
        assert!(!store.confirmed("lead", "two"));
        assert_eq!(manager.load_events("lead").unwrap(), lead_event);
        assert_eq!(
            manager.load_events(&storage_id("lead/member")).unwrap(),
            member_event
        );
        store.release(&AgentChange {
            id: 2,
            session: member.into(),
            parent: Some("lead".into()),
            status: atomcode_harness::agent::AgentStatus::Idle,
        });
        assert!(!store.confirmed(member, "two"));
        assert!(store.confirmed("lead", "one"));
    }

    #[tokio::test]
    async fn opening_the_session_and_replaying_it_read_its_log_once() {
        let (_dir, manager, store) = leased_sessions();
        let lease = &store.session.lease;
        let mut meta = SessionMeta::new("lead", "", 0);
        meta.owner = StorageOwner::Native;
        manager
            .create_event_session(lease, &SessionHeader::new("lead"), &meta)
            .unwrap();
        let said = |seq| LoggedEvent {
            seq,
            at: 1,
            event: SessionEvent::Notice {
                turn: 0,
                notice: atomcode_kernel::session::NoticeKind::SessionInterrupted,
                detail: "kept".into(),
                retry: None,
            },
        };
        store.append_now(&[said(1)]).unwrap();
        let open = || {
            let (.., log) = manager
                .open_for_resume_with_log(lease, &mut Vec::new())
                .unwrap();
            *store.session.opened_log.lock().unwrap() = log;
        };

        open();
        // Same length, different words: only a second read could tell.
        let path = manager.events_path("lead").unwrap();
        let on_disk = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, on_disk.replace("kept", "read")).unwrap();
        assert_eq!(store.load("lead").await.unwrap(), [said(1)]);
        std::fs::write(&path, &on_disk).unwrap();

        // Taken once, so a later agent reads what the log says by then.
        store.append_now(&[said(2)]).unwrap();
        assert_eq!(store.load("lead").await.unwrap(), [said(1), said(2)]);

        // A log that grew after it was opened is read again.
        open();
        store.append_now(&[said(3)]).unwrap();
        assert_eq!(
            store.load("lead").await.unwrap(),
            [said(1), said(2), said(3)]
        );
    }

    #[test]
    fn removing_another_incarnation_cannot_release_the_current_members_lease() {
        let (_dir, manager, store) = leased_sessions();
        let mut removed = AgentChange {
            id: 1,
            session: "lead/member".into(),
            parent: Some("lead".into()),
            status: atomcode_harness::agent::AgentStatus::Idle,
        };
        store.release(&removed);
        assert!(matches!(
            manager.acquire_lease(&storage_id("lead/member")),
            Err(atomcode_capabilities::session::SessionStoreError::SessionInUse { .. })
        ));
        removed.id = 2;
        store.release(&removed);
        assert!(manager.acquire_lease(&storage_id("lead/member")).is_ok());
    }

    fn create_child(store: &Store, name: &str, kind: DelegatedKind, events: &[SessionEvent]) {
        let manager = &store.session.store;
        let id = storage_id(name);
        let lease = manager.acquire_lease(&id).unwrap();
        let mut meta = SessionMeta::new(&id, "/workspace", 1);
        meta.owner = StorageOwner::Native;
        meta.parent = Some("lead".into());
        let mut header = SessionHeader::new(name);
        header.parent = meta.parent.clone();
        manager
            .create_event_session(&lease, &header, &meta)
            .unwrap();
        store.delegated.lock().unwrap().insert(
            name.to_owned(),
            Delegated {
                last_extension: None,
                agent_id: 2,
                lease,
                broken: false,
                kind,
            },
        );
        let batch: Vec<_> = events
            .iter()
            .enumerate()
            .map(|(i, event)| LoggedEvent {
                seq: (i + 1) as u64,
                at: 1,
                event: event.clone(),
            })
            .collect();
        store.append_delegated(name, &batch).unwrap().unwrap();
        store.release(&AgentChange {
            id: 2,
            session: name.into(),
            parent: Some("lead".into()),
            status: AgentStatus::Idle,
        });
    }

    #[test]
    fn a_stopped_member_keeps_its_readable_log_but_its_lease_is_released() {
        let (_dir, manager, store) = leased_sessions();
        store.delegated.lock().unwrap().clear();
        create_child(
            &store,
            "lead/member",
            DelegatedKind::Member,
            &[SessionEvent::Stopped { turn: 1 }],
        );
        assert_eq!(
            manager
                .load_events(&storage_id("lead/member"))
                .unwrap()
                .len(),
            1
        );
        assert!(manager.acquire_lease(&storage_id("lead/member")).is_ok());
    }

    #[test]
    fn repeated_tasks_leave_no_files_but_an_interrupted_task_remains_readable() {
        let (_dir, manager, store) = leased_sessions();
        let files = || {
            std::fs::read_dir(manager.root())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let before = files();
        let end = SessionEvent::TurnEnd {
            turn: 1,
            stop: atomcode_kernel::event::StopReason::Stopped,
            error: None,
        };
        for i in 0..100 {
            create_child(
                &store,
                &format!("sub-{i}"),
                DelegatedKind::Task,
                std::slice::from_ref(&end),
            );
            assert_eq!(files(), before);
        }
        create_child(
            &store,
            "sub-interrupted",
            DelegatedKind::Task,
            &[end, SessionEvent::TurnStart { turn: 2 }],
        );
        assert_eq!(manager.load_events("sub-interrupted").unwrap().len(), 2);
    }
}
