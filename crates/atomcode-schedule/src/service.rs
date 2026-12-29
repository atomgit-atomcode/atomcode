//! One management surface for CLI, TUI, daemon and injected model tools.
use crate::{
    os::{InstallState, OsScheduler},
    timing, Conflict, Definition, RunEvent, Store,
};
use anyhow::Result;
use atomcode_config::i18n::{t, Msg};
use atomcode_config::schedule::ScheduleTask;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone)]
pub struct Service {
    pub store: Store,
    os: Option<Arc<dyn OsScheduler + Send + Sync>>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    #[serde(flatten)]
    pub definition: Definition,
    pub registration: String,
    pub registration_error: Option<String>,
    pub next_run: Option<timing::NextRun>,
    pub last_run: Option<RunEvent>,
    pub running: bool,
}
/// The occurrence that is due at `now`, if any.
///
/// This lives here instead of in the Android-only runner so the rule can be
/// tested on any machine — that runner is compiled only for `target_os =
/// "android"`, so a mistake in this predicate would otherwise surface only on a
/// phone. (It did: the first version compared `entry.next_run`, which is a
/// prediction of the *future* occurrence, so no task ever fired.)
///
/// The question is "has an occurrence arrived that no run has covered yet":
/// the latest occurrence at or before `now` is due when the last recorded run
/// started or finished before it.
///
/// The answer is the **occurrence's own instant**, not a boolean. That instant
/// is what identifies the run: it is the same for every sweep within that
/// occurrence, so a retry after the app was killed recognises the run instead of
/// starting a second one. (`entry.next_run` cannot serve that purpose — it is
/// recomputed as "the next future occurrence" on every read, so it changes
/// between two sweeps of the very same occurrence.)
pub fn due_occurrence(entry: &Entry, now: i64) -> Option<i64> {
    let task = &entry.definition.task;
    if !task.enabled || entry.running {
        return None;
    }
    // Not one from before the task was there to run: made at ten, "every day at nine"
    // is first due tomorrow.
    let occurrence = crate::timing::previous(task, now).filter(|at| *at > task.created_at)?;
    let covered = entry.last_run.as_ref().and_then(last_run_at);
    match covered {
        Some(last) if last >= occurrence => None,
        _ => Some(occurrence),
    }
}

/// Whether this entry should be started at `now`.
pub fn due_at(entry: &Entry, now: i64) -> bool {
    due_occurrence(entry, now).is_some()
}

/// The earliest instant some enabled entry is next due, in unix seconds.
///
/// A phone kills a background process whenever it wants to, so the runtime cannot
/// be the only thing that knows a task is coming: the host sets a system alarm for
/// this instant and the alarm brings the process back. `None` means nothing is
/// scheduled, and an alarm should be cancelled rather than left to wake the phone
/// for a task that no longer exists.
///
/// Same placement rule as [`due_occurrence`]: the caller is the Android-only
/// runner, so the arithmetic lives here where any machine can test it. `timing::next`
/// is the same function the panel's "next run" uses, so the alarm and the displayed
/// time cannot disagree.
pub fn next_occurrence(entries: &[Entry], now: i64) -> Option<i64> {
    entries
        .iter()
        .filter(|entry| entry.definition.task.enabled)
        .filter_map(|entry| crate::timing::next(&entry.definition.task, now).map(|next| next.at))
        .min()
}

/// When the recorded run event happened, whatever kind it is.
fn last_run_at(event: &RunEvent) -> Option<i64> {
    match event {
        RunEvent::Started { at, .. }
        | RunEvent::Session { at, .. }
        | RunEvent::Finished { at, .. } => Some(*at),
    }
}

impl Service {
    pub fn new(store: Store, os: Option<Arc<dyn OsScheduler + Send + Sync>>) -> Self {
        Self { store, os }
    }
    pub fn system(root: impl Into<std::path::PathBuf>) -> Self {
        Self::new(Store::new(root), crate::os::current().ok().map(Arc::from))
    }
    /// Read durable launch admission without starting or retrying a worker.
    pub fn launch_receipt(&self, request_id: &str) -> Result<Option<LaunchReceipt>> {
        if !crate::valid_id(request_id) || request_id.len() > 128 {
            anyhow::bail!(t(Msg::ScheduleInvalidRunRequestId));
        }
        match std::fs::read(
            self.store
                .root
                .join("launches")
                .join(format!("{request_id}.json")),
        ) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    pub fn catalog(&self) -> Result<Vec<Entry>> {
        self.store
            .list()?
            .into_iter()
            .map(|d| self.entry(d, None))
            .collect()
    }
    pub fn inspect(&self, id: &str) -> Result<Entry> {
        self.entry(self.store.get(id)?, None)
    }
    fn entry(&self, definition: Definition, registration_error: Option<String>) -> Result<Entry> {
        let id = &definition.task.id;
        let mut registration_error = registration_error.or(self.store.registration_error(id)?);
        let registration = if registration_error.is_some() {
            "error"
        } else {
            match self.os.as_ref().map(|os| os.status(id)) {
                Some(InstallState::Installed) => "registered",
                Some(InstallState::Missing) => "missing",
                Some(InstallState::Unknown(error)) => {
                    registration_error = Some(error);
                    "unknown"
                }
                None => "unknown",
            }
        }
        .to_string();
        self.store.recover_interrupted(id)?;
        let last_run = self.store.latest_event(id)?;
        let running = self.store.running(id)?;
        let next_run = definition
            .task
            .enabled
            .then(|| timing::next(&definition.task, crate::now()))
            .flatten();
        Ok(Entry {
            definition,
            registration,
            registration_error,
            next_run,
            last_run,
            running,
        })
    }
    /// Persist intent first; registration failure is visible and repairable.
    pub fn save(&self, task: &ScheduleTask, expected: Option<&str>) -> Result<Entry> {
        let _operation = self.store.operation_lock()?;
        self.save_locked(task, expected)
    }
    fn save_locked(&self, task: &ScheduleTask, expected: Option<&str>) -> Result<Entry> {
        let previous = expected.map(|_| self.store.get(&task.id)).transpose()?;
        if let (Some(previous), Some(expected)) = (&previous, expected) {
            if previous.revision != expected {
                anyhow::bail!(Conflict::new(t(
                    Msg::ScheduleTaskChangedReloadBeforeEditing
                )));
            }
        }
        let mut normalized = task.clone();
        normalized.schedule = timing::normalized_schedule(&task.schedule)?;
        let same_rule = previous.as_ref().is_some_and(|previous| {
            timing::normalized_schedule(&previous.task.schedule)
                .ok()
                .and_then(|rule| serde_json::to_value(rule).ok())
                == serde_json::to_value(&normalized.schedule).ok()
        });
        let registration_changed = previous.as_ref().is_none_or(|previous| {
            (task.enabled && !same_rule) || previous.task.enabled != task.enabled
        });
        if let Some(previous) = &previous {
            normalized.created_at = previous.task.created_at;
            if same_rule {
                // Preserve an equivalent legacy clock spelling and its revision.
                normalized.schedule = previous.task.schedule.clone();
            }
            // The time it counts from: a new rule, and a task switched on again, owe
            // nothing for what passed before (see `due_occurrence`).
            if !same_rule || (!previous.task.enabled && normalized.enabled) {
                normalized.created_at = crate::now();
            }
        } else {
            normalized.created_at = crate::now();
        }
        let definition = self.store.put(&normalized, expected)?;
        if !registration_changed {
            // Content edits must not restart OS interval timers. A failed
            // registration remains visible until an explicit repair or rule edit.
            return self.entry(definition, None);
        }
        let error = match &self.os {
            Some(os) => if task.enabled {
                os.install_at(&normalized, &self.store.root)
            } else {
                os.uninstall(&task.id)
            }
            .err()
            .map(|e| format!("{e:#}")),
            None => Some(t(Msg::ScheduleOsSchedulerUnavailable).into()),
        };
        self.store.record_registration(&task.id, &error)?;
        self.entry(definition, error)
    }
    pub fn remove(&self, id: &str, revision: &str) -> Result<Option<String>> {
        let _operation = self.store.operation_lock()?;
        self.remove_locked(id, revision)
    }
    fn remove_locked(&self, id: &str, revision: &str) -> Result<Option<String>> {
        self.store.remove(id, revision)?;
        // Saved definition is authoritative: a leftover OS trigger cannot run a
        // deleted task. Still report cleanup failure instead of false success.
        Ok(self
            .os
            .as_ref()
            .and_then(|os| os.uninstall(id).err())
            .map(|e| {
                t(Msg::ScheduleTaskDefinitionDeletedOsRegistrationCleanup {
                    error: &format!("{:#}", e),
                })
                .into_owned()
            }))
    }
    pub fn reconcile(&self, id: &str) -> Result<Entry> {
        let _operation = self.store.operation_lock()?;
        let definition = self.store.get(id)?;
        let error = match &self.os {
            Some(os) => if definition.task.enabled {
                timing::validate(&definition.task)?;
                os.install_at(&definition.task, &self.store.root)
            } else {
                os.uninstall(id)
            }
            .err()
            .map(|e| format!("{e:#}")),
            None => Some(t(Msg::ScheduleOsSchedulerUnavailable).into()),
        };
        self.store.record_registration(id, &error)?;
        self.entry(definition, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct BrokenOs;
    impl OsScheduler for BrokenOs {
        fn install(&self, _: &ScheduleTask) -> Result<()> {
            anyhow::bail!("scheduler permission denied")
        }
        fn uninstall(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn status(&self, _: &str) -> InstallState {
            InstallState::Missing
        }
    }
    #[test]
    fn registration_failures_survive_reload_without_losing_the_definition() {
        let root = tempfile::tempdir().unwrap();
        let service = Service::new(Store::new(root.path()), Some(Arc::new(BrokenOs)));
        let task = serde_json::from_value(serde_json::json!({"id":"test", "title":"Test", "prompt":"Review", "cwd":std::env::temp_dir(), "schedule":{"kind":"daily","time":"09:00"}})).unwrap();
        let result = service.save(&task, None).unwrap();
        assert_eq!(result.registration, "error");
        assert!(result
            .registration_error
            .unwrap()
            .contains("permission denied"));
        let restored = Service::new(Store::new(root.path()), Some(Arc::new(BrokenOs)));
        assert_eq!(restored.catalog().unwrap()[0].registration, "error");
        assert_eq!(restored.store.get("test").unwrap().task.title, "Test");
        assert!(restored.store.history("test").unwrap().is_empty());
    }

    /// Build an entry without touching the store, so the predicate is what is
    /// under test rather than the file layout.
    fn entry(enabled: bool, running: bool, created_at: i64, last_run_at: Option<i64>) -> Entry {
        let task = serde_json::from_value(serde_json::json!({
            "id": "t", "title": "T", "prompt": "p", "cwd": std::env::temp_dir(),
            // 每分钟一次：到期时刻就是 created_at + n*60，便于精确断言。
            "schedule": {"kind": "interval", "every_minutes": 1},
            "created_at": created_at,
            "enabled": enabled
        }))
        .unwrap();
        Entry {
            definition: crate::Definition {
                task,
                revision: "rev".into(),
            },
            registration: "unknown".into(),
            registration_error: None,
            next_run: None,
            last_run: last_run_at.map(|at| crate::RunEvent::Finished {
                run_id: "r".into(),
                status: "ok".into(),
                error: None,
                at,
            }),
            running,
        }
    }

    /// The due occurrence's own instant is what identifies a run.
    ///
    /// It has to be the *occurrence*, not the schedule's next prediction: the
    /// next prediction is recomputed as "the next future occurrence" on every
    /// read, so it changes between two sweeps of the very same occurrence — and
    /// a run keyed on it is never recognised as the same one, so the lease
    /// cannot deduplicate it.
    #[test]
    fn the_due_occurrence_is_the_same_instant_for_every_sweep_of_it() {
        let created = 1_800_000_000;
        // Two sweeps inside the same occurrence (created+120 .. created+180).
        let first = created + 125;
        let second = created + 179;
        let pending = entry(true, false, created, None);
        assert_eq!(due_occurrence(&pending, first), Some(created + 120));
        assert_eq!(
            due_occurrence(&pending, second),
            Some(created + 120),
            "the same occurrence, so the same run"
        );
        // The next occurrence arrives: now it is a different run.
        assert_eq!(due_occurrence(&pending, created + 181), Some(created + 180));
        // A run that already covered this occurrence is not due again.
        let covered = entry(true, false, created, Some(created + 121));
        assert_eq!(due_occurrence(&covered, first), None);
    }

    /// An entry whose only interesting property is its interval.
    fn entry_every(every_minutes: u32, enabled: bool, created_at: i64) -> Entry {
        let task = serde_json::from_value(serde_json::json!({
            "id": format!("t{every_minutes}"),
            "title": "T",
            "prompt": "p",
            "cwd": std::env::temp_dir(),
            "schedule": {"kind": "interval", "every_minutes": every_minutes},
            "created_at": created_at,
            "enabled": enabled
        }))
        .unwrap();
        Entry {
            definition: crate::Definition {
                task,
                revision: "rev".into(),
            },
            registration: "unknown".into(),
            registration_error: None,
            next_run: None,
            last_run: None,
            running: false,
        }
    }

    /// The alarm has to ring for the earliest enabled task, and only for one that
    /// can actually run — a disabled task must not keep waking the phone, and an
    /// empty list has to clear the alarm rather than leave a stale one.
    #[test]
    fn the_next_wake_is_the_earliest_enabled_task() {
        let created = 1_800_000_000;
        let now = created + 30;

        let entries = vec![entry_every(5, true, created), entry_every(1, true, created)];
        assert_eq!(next_occurrence(&entries, now), Some(created + 60));

        let entries = vec![
            entry_every(1, false, created),
            entry_every(5, true, created),
        ];
        assert_eq!(
            next_occurrence(&entries, now),
            Some(created + 300),
            "a disabled task cannot arm the alarm, however soon it would be"
        );

        assert_eq!(next_occurrence(&[], now), None);
    }

    #[test]
    fn a_task_owes_nothing_for_a_time_before_it_was_made() {
        let now = 1_800_000_000;
        let mut daily = entry(true, false, 0, None);
        daily.definition.task.schedule = atomcode_config::schedule::Schedule::Daily {
            time: "09:00".into(),
        };
        let last = crate::timing::previous(&daily.definition.task, now).expect("a day ago at most");
        daily.definition.task.created_at = last + 60;
        assert_eq!(due_occurrence(&daily, now), None);
        assert_eq!(
            due_occurrence(&daily, last + 24 * 60 * 60 + 60 * 60),
            Some(last + 24 * 60 * 60)
        );
        daily.definition.task.created_at = last - 60;
        assert_eq!(due_occurrence(&daily, now), Some(last));
    }

    #[test]
    fn a_task_runs_only_when_enabled_idle_and_its_occurrence_is_uncovered() {
        // 每分钟一次，锚点是创建时刻：到期时刻 = created + n*60。
        let created = 1_800_000_000;
        let now = created + 125; // 已过 created+120 这次

        assert!(
            due_at(&entry(true, false, created, None), now),
            "occurrence arrived and nothing has run yet"
        );
        // 三种绝不能跑的情况。
        assert!(!due_at(&entry(false, false, created, None), now), "paused");
        assert!(
            !due_at(&entry(true, true, created, None), now),
            "already running"
        );
        assert!(
            !due_at(&entry(true, false, created, None), created + 59),
            "the first occurrence has not arrived yet"
        );

        // 已经跑过这次就不再跑；只跑过上一次的仍然要跑。
        assert!(
            !due_at(&entry(true, false, created, Some(created + 121)), now),
            "this occurrence was handled"
        );
        assert!(
            due_at(&entry(true, false, created, Some(created + 60)), now),
            "the run belongs to the previous occurrence, so this one is still due"
        );
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Mutation {
    Create {
        task: ScheduleTask,
    },
    Update {
        task: ScheduleTask,
        expected: String,
    },
    Delete {
        id: String,
        expected: String,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MutationResult {
    pub entry: Option<Entry>,
    pub deleted_id: Option<String>,
    pub warning: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Receipt {
    fingerprint: String,
    result: MutationResult,
}
impl Service {
    /// A successfully recorded operation can be retried after losing its HTTP
    /// reply, without repeating OS mutations or resurrecting a deleted task.
    pub fn apply(&self, request_id: &str, mutation: &Mutation) -> Result<MutationResult> {
        self.apply_if(request_id, mutation, || false)
    }
    pub fn apply_if(
        &self,
        request_id: &str,
        mutation: &Mutation,
        cancelled: impl Fn() -> bool,
    ) -> Result<MutationResult> {
        use std::io::Write;
        if !crate::valid_id(request_id) || request_id.len() > 128 {
            anyhow::bail!(t(Msg::ScheduleInvalidOperationId));
        }
        let _operation = self.store.operation_lock()?;
        if cancelled() {
            anyhow::bail!(t(Msg::ScheduleCancelledBeforeAutomationMutation));
        }
        let dir = self.store.root.join("receipts");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{request_id}.json"));
        let fingerprint = crate::revision(&serde_json::to_vec(mutation)?);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let receipt: Receipt = serde_json::from_slice(&bytes)?;
                if receipt.fingerprint != fingerprint {
                    anyhow::bail!(Conflict::new(t(
                        Msg::ScheduleOperationIdAlreadyUsedDifferentRequest
                    )));
                }
                return Ok(receipt.result);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let result = match mutation {
            Mutation::Create { task } => MutationResult {
                entry: Some(self.save_locked(task, None)?),
                deleted_id: None,
                warning: None,
            },
            Mutation::Update { task, expected } => MutationResult {
                entry: Some(self.save_locked(task, Some(expected))?),
                deleted_id: None,
                warning: None,
            },
            Mutation::Delete { id, expected } => {
                let warning = self.remove_locked(id, expected)?;
                MutationResult {
                    entry: None,
                    deleted_id: Some(id.clone()),
                    warning,
                }
            }
        };
        let receipt = Receipt {
            fingerprint,
            result: result.clone(),
        };
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        temp.write_all(&serde_json::to_vec(&receipt)?)?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e| e.error)?;
        Ok(result)
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    #[test]
    fn replaying_an_acknowledged_create_never_resurrects_a_later_deleted_task() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::new(Store::new(dir.path()), None);
        let task: ScheduleTask = serde_json::from_value(serde_json::json!({"id":"test", "title":"Test", "prompt":"Review", "cwd":std::env::temp_dir(), "schedule":{"kind":"daily","time":"09:00"}})).unwrap();
        let create = Mutation::Create { task: task.clone() };
        let created = service
            .apply("create-operation", &create)
            .unwrap()
            .entry
            .unwrap();
        service
            .apply(
                "delete-operation",
                &Mutation::Delete {
                    id: task.id.clone(),
                    expected: created.definition.revision,
                },
            )
            .unwrap();
        assert!(service
            .apply("create-operation", &create)
            .unwrap()
            .entry
            .is_some());
        assert!(service.catalog().unwrap().is_empty());
        let mut changed = task;
        changed.title = "Different".into();
        assert!(service
            .apply("create-operation", &Mutation::Create { task: changed })
            .is_err());
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LaunchReceipt {
    pub request_id: String,
    pub task_id: String,
    pub revision: String,
    pub state: String,
    pub error: Option<String>,
}
impl Service {
    pub fn launch(&self, id: &str, request_id: &str, expected: &str) -> Result<LaunchReceipt> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if !crate::valid_id(request_id) || request_id.len() > 128 {
            anyhow::bail!(t(Msg::ScheduleInvalidRunRequestId));
        }
        let _operation = self.store.operation_lock()?;
        let dir = self.store.root.join("launches");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{request_id}.json"));
        match std::fs::read(&path) {
            Ok(bytes) => {
                let receipt: LaunchReceipt = serde_json::from_slice(&bytes)?;
                if receipt.task_id != id || receipt.revision != expected {
                    anyhow::bail!(Conflict::new(t(
                        Msg::ScheduleRunRequestIdAlreadyBelongsAnother
                    )));
                }
                return Ok(receipt);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let definition = self.store.get(id)?;
        if definition.revision != expected {
            anyhow::bail!(Conflict::new(t(
                Msg::ScheduleTaskChangedReloadBeforeRunning
            )));
        }
        let task = definition.task;
        if !task.enabled {
            anyhow::bail!(t(Msg::ScheduleTaskDisabled));
        }
        if self.store.running(id)? {
            anyhow::bail!(Conflict::new(t(Msg::ScheduleTaskAlreadyRunning)));
        }
        let binary = crate::os::execution_binary()?;
        let mut receipt = LaunchReceipt {
            request_id: request_id.into(),
            task_id: id.into(),
            revision: expected.into(),
            state: "uncertain".into(),
            error: Some(t(Msg::ScheduleLaunchAdmittedInspectTaskHistoryBefore).into()),
        };
        let save = |receipt: &LaunchReceipt| -> Result<()> {
            let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
            temp.write_all(&serde_json::to_vec(receipt)?)?;
            temp.as_file().sync_all()?;
            temp.persist(&path).map_err(|e| e.error)?;
            Ok(())
        };
        save(&receipt)?;
        let mut worker = Command::new(binary);
        // The run goes on when the terminal it was started from is closed, or stopped
        // with Ctrl+C.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut worker, 0);
        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
            std::os::windows::process::CommandExt::creation_flags(
                &mut worker,
                0x0800_0000 | 0x0000_0200,
            );
        }
        match worker
            .args([
                "schedule",
                "run",
                id,
                "--store",
                self.store
                    .root
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!(t(Msg::ScheduleSchedulePathValidUnicode)))?,
                "--request-id",
                request_id,
                "--expected-revision",
                expected,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                let store = self.store.clone();
                let task_id = id.to_string();
                let request_id = request_id.to_string();
                std::thread::spawn(move || {
                    let result = child.wait();
                    // A CLI that exited before acquiring its admission claim
                    // cannot have started model/tool work. Record that failure
                    // rather than leaving a successful spawn as false success.
                    if matches!(store.request_claimed(&task_id, &request_id), Ok(false)) {
                        let _ = store.record_rejected(
                            &task_id,
                            &request_id,
                            t(Msg::ScheduleWorkerExitedBeforeRunInitialization {
                                result: &format!("{:?}", result),
                            })
                            .into_owned(),
                        );
                    }
                });
                receipt.state = "accepted".into();
                receipt.error = None;
            }
            Err(error) => {
                receipt.state = "error".into();
                receipt.error = Some(error.to_string());
            }
        }
        save(&receipt)?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod edit_timing_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Scheduler {
        installs: AtomicUsize,
        removals: AtomicUsize,
    }
    impl OsScheduler for Scheduler {
        fn install(&self, _: &ScheduleTask) -> Result<()> {
            self.installs.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn uninstall(&self, _: &str) -> Result<()> {
            self.removals.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn status(&self, _: &str) -> InstallState {
            InstallState::Installed
        }
    }
    fn task() -> ScheduleTask {
        serde_json::from_value(serde_json::json!({"id":"edit", "title":"Review", "prompt":"Original", "cwd":std::env::temp_dir(),"created_at":1000,"schedule":{"kind":"interval","every_minutes":10}})).unwrap()
    }
    #[test]
    fn content_edits_and_noops_keep_the_timer_and_stale_noops_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let scheduler = Arc::new(Scheduler::default());
        let service = Service::new(Store::new(dir.path()), Some(scheduler.clone()));
        let original = service.store.put(&task(), None).unwrap();
        let mut changed = original.task.clone();
        changed.title = "Renamed".into();
        changed.prompt = "New instruction".into();
        let saved = service.save(&changed, Some(&original.revision)).unwrap();
        assert_eq!(saved.definition.task.created_at, 1000);
        assert_eq!(scheduler.installs.load(Ordering::SeqCst), 0);
        let bytes = std::fs::read(service.store.path("edit").unwrap()).unwrap();
        let repeated = service
            .save(&saved.definition.task, Some(&saved.definition.revision))
            .unwrap();
        assert_eq!(repeated.definition.revision, saved.definition.revision);
        assert_eq!(
            bytes,
            std::fs::read(service.store.path("edit").unwrap()).unwrap()
        );
        assert!(service
            .save(&saved.definition.task, Some(&original.revision))
            .is_err());
        assert_eq!(scheduler.installs.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn editing_a_paused_task_does_not_touch_registration_and_resuming_reanchors_it() {
        let dir = tempfile::tempdir().unwrap();
        let scheduler = Arc::new(Scheduler::default());
        let service = Service::new(Store::new(dir.path()), Some(scheduler.clone()));
        let mut paused = task();
        paused.enabled = false;
        let original = service.store.put(&paused, None).unwrap();
        paused.schedule = atomcode_config::schedule::Schedule::Interval { every_minutes: 20 };
        let edited = service.save(&paused, Some(&original.revision)).unwrap();
        assert_eq!(scheduler.removals.load(Ordering::SeqCst), 0);
        assert_eq!(scheduler.installs.load(Ordering::SeqCst), 0);
        // A resumed OS interval starts afresh, including when its old anchor is stale.
        let mut resumed = edited.definition.task.clone();
        resumed.enabled = true;
        resumed.created_at = 1000;
        let resumed = service
            .save(&resumed, Some(&edited.definition.revision))
            .unwrap();
        assert!(resumed.definition.task.created_at > 1000);
        assert_eq!(scheduler.installs.load(Ordering::SeqCst), 1);
    }
    #[test]
    fn interval_changes_reset_the_anchor_but_equivalent_clock_edits_do_not_register() {
        let dir = tempfile::tempdir().unwrap();
        let scheduler = Arc::new(Scheduler::default());
        let service = Service::new(Store::new(dir.path()), Some(scheduler.clone()));
        let original = service.store.put(&task(), None).unwrap();
        let mut changed = original.task;
        changed.schedule = atomcode_config::schedule::Schedule::Interval { every_minutes: 20 };
        let saved = service.save(&changed, Some(&original.revision)).unwrap();
        assert!(saved.definition.task.created_at > 1000);
        assert_eq!(scheduler.installs.load(Ordering::SeqCst), 1);
        let mut daily = task();
        daily.id = "daily".into();
        daily.schedule = atomcode_config::schedule::Schedule::Daily {
            time: "9:00".into(),
        };
        let original = service.store.put(&daily, None).unwrap();
        daily.schedule = atomcode_config::schedule::Schedule::Daily {
            time: "09:00".into(),
        };
        let saved = service.save(&daily, Some(&original.revision)).unwrap();
        assert_eq!(saved.definition.revision, original.revision);
        assert_eq!(scheduler.installs.load(Ordering::SeqCst), 1);
    }
}
