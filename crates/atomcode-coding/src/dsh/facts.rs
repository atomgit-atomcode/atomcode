//! A journal cursor belongs to one sidecar connection and one live session.
use super::{drive::Drive, *};
use atomcode_harness::session::SessionEvent;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

pub(super) struct Journal {
    epoch: uuid::Uuid,
    generation: uuid::Uuid,
    member_id: Option<atomcode_harness::agent::AgentId>,
    retired: std::sync::atomic::AtomicBool,
    current: Arc<Mutex<Option<uuid::Uuid>>>,
    cursor: Mutex<Option<Cursor>>,
    advanced: tokio::sync::Notify,
    filesystem: super::filesystem::Operations,
    shell_files: Arc<atomcode_capabilities::tools::bash::batch::SpillFiles>,
    pub(super) watches: super::watches::Watches,
    pub closed: OnceLock<CancellationToken>,
}

impl Journal {
    pub fn new(current: Arc<Mutex<Option<uuid::Uuid>>>) -> Self {
        let epoch = uuid::Uuid::new_v4();
        Self {
            epoch,
            generation: epoch,
            member_id: None,
            retired: false.into(),
            cursor: Default::default(),
            advanced: Default::default(),
            filesystem: Default::default(),
            shell_files: Default::default(),
            watches: Default::default(),
            closed: Default::default(),
            current,
        }
    }
    /// Install this generation before its first callback. An append already
    /// holding the epoch lock finishes before the replacement reads its seed.
    pub fn activate(&self) -> bool {
        self.current.lock().unwrap().replace(self.epoch).is_some()
    }

    pub fn member(&self, id: atomcode_harness::agent::AgentId) -> Self {
        let mut child = Self::new(self.current.clone());
        child.generation = self.generation;
        child.member_id = Some(id);
        if let Some(closed) = self.closed.get() {
            let _ = child.closed.set(closed.clone());
        }
        child
    }

    /// Whether a rewind has retired this journal since it was activated.
    pub fn retired(&self) -> bool {
        *self.current.lock().unwrap() != Some(self.epoch)
    }

    pub fn check_drive_epoch(&self, epoch: &Value) -> anyhow::Result<()> {
        let _current = self.active()?;
        anyhow::ensure!(epoch == &json!(self.epoch), "obsolete shadow epoch");
        Ok(())
    }

    pub fn retire(&self) {
        let _epoch = self.current.lock().unwrap();
        self.retired
            .store(true, std::sync::atomic::Ordering::Release);
        self.retire_resources();
        self.advanced.notify_waiters();
    }

    pub fn retire_resources(&self) {
        self.watches.retire();
        self.shell_files.retire();
    }

    fn active(&self) -> anyhow::Result<std::sync::MutexGuard<'_, Option<uuid::Uuid>>> {
        let epoch = self.current.lock().unwrap();
        anyhow::ensure!(
            *epoch == Some(self.generation)
                && !self.retired.load(std::sync::atomic::Ordering::Acquire),
            "obsolete shadow epoch"
        );
        Ok(epoch)
    }
}

struct Cursor {
    agent: std::sync::Weak<atomcode_harness::agent::Agent>,
    seen: HashMap<uuid::Uuid, [u8; 32]>,
    next: u64,
}

impl Journal {
    /// JS waits for its own call's last acknowledgement. Check that the
    /// advertised sequence also exists on this side before exposing a result.
    pub fn verify_result(&self, response: &Value) -> Result<(), String> {
        let through = response["factsThrough"]
            .as_u64()
            .ok_or("missing DSH fact watermark")?;
        let cursor = self.cursor.lock().unwrap();
        let _epoch = self.active().map_err(|e| e.to_string())?;
        let confirmed = cursor.as_ref().map_or(0, |state| state.next - 1);
        if through > confirmed {
            return Err("DSH result refers to an unconfirmed extension fact".into());
        }
        Ok(())
    }

    pub async fn invoke(
        &self,
        drive: &Drive,
        method: &str,
        params: Value,
        cancel: CancellationToken,
    ) -> anyhow::Result<Value> {
        if method == "fact/open" {
            // Mount can finish before the runtime creates its lead.
            let agent = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let Some(agent) = drive
                        .agents
                        .upgrade()
                        .and_then(|agents| agents.by_session(&drive.session))
                    {
                        anyhow::ensure!(
                            self.member_id.is_none_or(|id| id == agent.id()),
                            "obsolete DSH member"
                        );
                        return Ok(agent);
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => anyhow::bail!("shadow attachment cancelled"),
                        _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                    }
                }
            })
            .await??;
            anyhow::ensure!(
                agent
                    .ctx()
                    .service::<crate::session_store::Store>()
                    .is_some(),
                "native journal unavailable"
            );
            let mut cursor = self.cursor.lock().unwrap();
            let _epoch = self.active()?;
            anyhow::ensure!(cursor.is_none(), "shadow already attached");
            let events = agent.session().events();
            let native_history = params["nativeHistory"] == true;
            let seed = super::history::seed(&events, native_history, &drive.session);
            let through = events.last().map_or(0, |item| item.seq);
            *cursor = Some(Cursor {
                agent: Arc::downgrade(&agent),
                seen: Default::default(),
                next: 1,
            });
            let mut open = json!({"shadowEpoch":self.epoch, "resume":drive.resume,"seed":seed});
            let cwd = std::path::absolute(agent.cwd().unwrap_or(&drive.cwd)).ok();
            if let Some(path) = cwd.as_deref().and_then(std::path::Path::to_str) {
                open["workingDirectory"] = json!(path);
                open["originalDirectory"] = json!(agent
                    .session()
                    .header()
                    .cwd
                    .as_deref()
                    .filter(|p| std::path::Path::new(p).is_absolute())
                    .unwrap_or(path));
            }
            if let Some(parent) = agent.parent() {
                open["parentSession"] = json!(parent);
            }
            if native_history {
                open["nativeThrough"] = through.into();
                open["status"] = json!(*drive.status.lock().unwrap());
            }
            return Ok(open);
        }
        anyhow::ensure!(
            params["shadowEpoch"] == json!(self.epoch),
            "obsolete shadow epoch"
        );
        if matches!(
            method,
            "workingDirectory/ensure"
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
            let agent = {
                let cursor = self.cursor.lock().unwrap();
                let _epoch = self.active()?;
                cursor
                    .as_ref()
                    .and_then(|c| c.agent.upgrade())
                    .ok_or_else(|| anyhow::anyhow!("shadow session ended"))?
            };
            let cwd = std::path::absolute(agent.cwd().unwrap_or(&drive.cwd))?;
            if method == "shell/run" {
                let result = super::shell::run(
                    &agent,
                    &cwd,
                    &params,
                    &self.filesystem,
                    self.shell_files.clone(),
                    cancel,
                )
                .await;
                self.check_drive_epoch(&params["shadowEpoch"])?;
                return result;
            }
            if method.starts_with("fs/watch") {
                let result = self
                    .watches
                    .request(method, &params, &agent, &cwd, &self.filesystem, cancel)
                    .await;
                self.check_drive_epoch(&params["shadowEpoch"])?;
                return result;
            }
            if method.starts_with("fs/") {
                let result = super::filesystem::request(
                    &agent,
                    &cwd,
                    method,
                    &params,
                    &self.filesystem,
                    cancel,
                )
                .await;
                self.check_drive_epoch(&params["shadowEpoch"])?;
                return result;
            }
            let fs = agent
                .ctx()
                .service::<atomcode_harness::seams::FsSvc>()
                .ok_or_else(|| anyhow::anyhow!("filesystem unavailable"))?;
            let info = tokio::select! {
                biased;
                _ = cancel.cancelled() => anyhow::bail!("directory check cancelled"),
                result = fs.info(&cwd) => result?,
            };
            anyhow::ensure!(info.exists && info.is_dir, "working directory unavailable");
            self.check_drive_epoch(&params["shadowEpoch"])?;
            return Ok(json!(cwd
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("directory is not UTF-8"))?));
        }
        if method == "session/read" {
            let after = params["after"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("missing journal offset"))?;
            let wait = params["wait"] == true;
            loop {
                let changed = drive.history_changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                let batch = {
                    let state = self.cursor.lock().unwrap();
                    let _epoch = self.active()?;
                    let agent = state
                        .as_ref()
                        .and_then(|s| s.agent.upgrade())
                        .ok_or_else(|| anyhow::anyhow!("shadow session ended"))?;
                    agent.session().read_after(after, |suffix| {
                        let count = suffix.len().min(128);
                        let chunk = &suffix[..count];
                        let through = chunk.last().map_or(after, |e| e.seq);
                        let status = *drive.status.lock().unwrap();
                        let changed = params["statusRevision"].as_u64().is_some_and(|previous| previous != status.0);
                        (!wait || count > 0 || changed).then(|| json!({
                            "through":through, "status":status, "more":count < suffix.len(),
                            "records":chunk.iter().filter_map(|record|super::history::native(record,&drive.session)).collect::<Vec<_>>()
                        }))
                    })
                };
                if let Some(batch) = batch {
                    return Ok(batch);
                }
                tokio::select! {
                    _ = cancel.cancelled() => anyhow::bail!("history subscription closed"),
                    _ = changed => {}
                }
            }
        }
        let seq = params["shadowSeq"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("missing shadow sequence"))?;
        let order = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let advanced = self.advanced.notified();
                tokio::pin!(advanced);
                advanced.as_mut().enable();
                self.active().map(drop)?;
                let next = self
                    .cursor
                    .lock()
                    .unwrap()
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("shadow is unavailable"))?
                    .next;
                if seq <= next {
                    return Ok(());
                }
                tokio::select! {
                    _ = cancel.cancelled() => anyhow::bail!("extension fact cancelled"),
                    _ = advanced => {}
                }
            }
        })
        .await;
        match order {
            Ok(result) => result?,
            Err(_) => {
                if let Some(closed) = self.closed.get() {
                    closed.cancel();
                }
                anyhow::bail!("extension fact sequence gap timed out");
            }
        }
        let mut state = self.cursor.lock().unwrap();
        let cursor = state
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("shadow is unavailable"))?;
        let id = serde_json::from_value::<uuid::Uuid>(params["factId"].clone())?;
        let fingerprint: [u8; 32] = Sha256::digest(serde_json::to_vec(&params)?).into();
        if let Some(prior) = cursor.seen.get(&id) {
            let _epoch = self.active()?;
            anyhow::ensure!(prior == &fingerprint, "conflicting extension fact");
            return Ok(json!(seq));
        }
        anyhow::ensure!(seq == cursor.next, "extension fact sequence gap");
        let agent = cursor
            .agent
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("shadow session ended"))?;
        let store = agent
            .ctx()
            .service::<crate::session_store::Store>()
            .ok_or_else(|| anyhow::anyhow!("native journal closed"))?;
        let event = &params["event"];
        let kind = event["type"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing event type"))?;
        let log = agent.session();
        log.with_publication(|| -> anyhow::Result<()> {
            anyhow::ensure!(
                !cancel.is_cancelled()
                    && drive
                        .agents
                        .upgrade()
                        .and_then(|agents| agents.by_session(&drive.session))
                        .is_some_and(|current| Arc::ptr_eq(&current, &agent)),
                "shadow session was retired"
            );
            let _epoch = self.active()?;
            atomcode_harness::session::commit(
                agent.ctx(),
                &log,
                SessionEvent::ExtensionFact {
                    turn: log.current_turn(),
                    ns: "dsh".into(),
                    fact_id: id.to_string(),
                    agent: drive.session.clone(),
                    origin: params["origin"].clone(),
                    event_type: kind.into(),
                    data: event.clone(),
                },
            );
            anyhow::ensure!(
                store.confirmed(agent.session_id(), &id.to_string()),
                "extension fact commit unconfirmed"
            );
            Ok(())
        })?;
        cursor.seen.insert(id, fingerprint);
        cursor.next += 1;
        self.advanced.notify_waiters();
        Ok(json!(seq))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_drive_message_from_a_retired_member_cannot_target_its_replacement() {
        let root = Journal::new(Default::default());
        root.activate();
        let old = root.member(42);
        let old_epoch = json!(old.epoch);
        old.check_drive_epoch(&old_epoch).unwrap();
        old.retire();
        let replacement = root.member(43);
        assert!(old.check_drive_epoch(&old_epoch).is_err());
        assert!(replacement.check_drive_epoch(&old_epoch).is_err());
        assert!(replacement.check_drive_epoch(&Value::Null).is_err());
        let current = json!(replacement.epoch);
        replacement.check_drive_epoch(&current).unwrap();
        Journal::new(root.current.clone()).activate();
        assert!(replacement.check_drive_epoch(&current).is_err());
    }
}
