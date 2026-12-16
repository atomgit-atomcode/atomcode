//! Reconcile persisted member incarnations from the runtime-owned agent registry.
//! A member binding owns only a mirror and a cursor, never a turn driver.
use super::{drive::Drive, facts::Journal, *};
use atomcode_harness::agent::{Agent, AgentId, AgentStatus};

#[derive(Clone)]
pub(super) struct Member {
    pub id: AgentId,
    pub drive: Drive,
    pub journal: Arc<Journal>,
    pub waiting_for_turn: tokio_util::sync::CancellationToken,
    retired: tokio_util::sync::CancellationToken,
}

#[derive(Default)]
pub(super) struct Members {
    live: Mutex<HashMap<String, Member>>,
    reconciling: tokio::sync::Mutex<()>,
}

impl Members {
    pub fn retire_resources(&self) {
        for member in self.live.lock().unwrap().values() {
            member.journal.retire_resources();
        }
    }

    pub fn get(&self, session: &str) -> Option<Member> {
        self.live.lock().unwrap().get(session).cloned()
    }

    pub async fn reconcile(
        &self,
        root: &Drive,
        journal: &Journal,
        rpc: &Arc<Connection>,
    ) -> Result<(), String> {
        let _serial = self.reconciling.lock().await;
        let agents = root.agents.upgrade().ok_or("DSH runtime registry closed")?;
        let members: HashMap<String, Arc<Agent>> = agents
            .list()
            .into_iter()
            .filter(|a| a.persist() && a.parent().is_some())
            .map(|a| (a.session_id().to_owned(), a))
            .collect();
        let retired = {
            let mut live = self.live.lock().unwrap();
            let mut retired = Vec::new();
            live.retain(|session, member| {
                if members.get(session).is_some_and(|a| a.id() == member.id) {
                    return true;
                }
                retired.push((session.clone(), member.clone()));
                false
            });
            retired
        };
        for (session, member) in retired {
            member.retired.cancel();
            member.drive.cancel_pending();
            member.journal.retire();
            member.drive.history_changed.notify_waiters();
            rpc.request("agent/detachMember", json!({"session":session}))
                .await
                .map_err(|e| e.to_string())?;
        }
        for (session, agent) in members {
            if self.get(&session).is_some() {
                continue;
            }
            let mut drive = root.clone().for_connection(false);
            drive.session = session.clone();
            drive.resume = {
                let mut seen = root.announced_members.lock().unwrap();
                seen.retain(|_, agent| agent.strong_count() > 0);
                let previous = seen.insert(session.clone(), Arc::downgrade(&agent));
                agent.was_resumed()
                    || previous.is_some_and(|old| old.ptr_eq(&Arc::downgrade(&agent)))
            };
            drive.history_changed = Default::default();
            drive.status = Default::default();
            let child = Arc::new(journal.member(agent.id()));
            let waiting_for_turn = tokio_util::sync::CancellationToken::new();
            let retired = tokio_util::sync::CancellationToken::new();
            {
                let mut live = self.live.lock().unwrap();
                drive.status.lock().unwrap().1 = agent.status() != AgentStatus::Idle;
                live.insert(
                    session.clone(),
                    Member {
                        id: agent.id(),
                        drive,
                        journal: child,
                        waiting_for_turn: waiting_for_turn.clone(),
                        retired: retired.clone(),
                    },
                );
            }
            // A creation listener can await a turn that cannot make its first
            // model request until this step has finished resolving the catalog.
            let rpc = rpc.clone();
            let attach = tokio::spawn(async move {
                let result = rpc
                    .request(
                        "agent/attachMember",
                        json!({"session":session,"notifyDriveWait":true}),
                    )
                    .await;
                if let Err(error) = result {
                    if !retired.is_cancelled() {
                        tracing::warn!(%error,%session,"DSH member attachment failed");
                        rpc.disconnect();
                        return Err(error.to_string());
                    }
                }
                Ok(())
            });
            tokio::select! {
                result = attach => result.map_err(|e|e.to_string())??,
                _ = waiting_for_turn.cancelled() => (),
            }
        }
        Ok(())
    }
}
