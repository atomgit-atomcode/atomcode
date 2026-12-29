use crate::i18n::{t as pt, Msg as PMsg};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Schedule {
    /// Triggered explicitly by an event, never registered with the OS.
    Manual,
    Daily {
        time: String,
    }, // "HH:MM"
    Weekly {
        weekday: u8,
        time: String,
    }, // weekday 1..=7 (1=Mon)
    Hourly,
    Interval {
        every_minutes: u32,
    },
    Cron {
        expr: String,
    },
}

/// Immutable execution options for an explicitly requested one-shot follow-up.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpTask {
    pub source_session: String,
    pub source_turn: u64,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScheduleTask {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub cwd: String,
    pub schedule: Schedule,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<FollowUpTask>,
    #[serde(default = "default_mode")]
    pub permission_mode: String, // "plan" | "accept_edits" | "auto"
    /// Whether `permission_mode: "auto"` is allowed to mean what it says here.
    ///
    /// A scheduled task runs with nobody watching, and `auto` answers approval
    /// requests inside the runtime — no driver ever sees them, so there is
    /// nothing left to refuse. Silently granting that to a task somebody typed
    /// `"auto"` into is how a phone in a pocket runs shell commands overnight.
    /// Without this flag `auto` degrades to `accept_edits` (edits yes, shell
    /// still asks); setting it is the deliberate "I know, run anyway".
    #[serde(default)]
    pub allow_unattended_auto: bool,
    #[serde(default = "default_notify")]
    pub notify: String, // "off" | "important" | "all"
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_run_at: Option<i64>,
    #[serde(default)]
    pub last_status: Option<String>,
}

fn default_mode() -> String {
    "plan".into()
}
fn default_notify() -> String {
    "important".into()
}
fn default_true() -> bool {
    true
}

pub fn schedules_root() -> PathBuf {
    crate::config::Config::config_dir().join("schedules")
}

/// A task id is used verbatim to build its on-disk `<id>.json` path, so it must
/// not be able to escape the schedules directory. Ids minted by `build_task`
/// (slug + uuid) are always in-shape, but `load`/`remove`/`enable`/`disable`/`run`
/// take an id straight from an untrusted CLI argument. Accept only a conservative
/// filename-safe alphabet and explicitly reject path separators and `..`.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id != ".."
        && !id.contains("..")
        && !id.contains('/')
        && !id.contains('\\')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn task_path_in(root: &std::path::Path, id: &str) -> std::io::Result<PathBuf> {
    if !valid_id(id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            pt(PMsg::ConfigInvalidScheduledTaskId {
                id: &format!("{:?}", id),
            })
            .into_owned(),
        ));
    }
    Ok(root.join(format!("{id}.json")))
}

fn save_in(root: &std::path::Path, task: &ScheduleTask) -> std::io::Result<()> {
    let path = task_path_in(root, &task.id)?;
    std::fs::create_dir_all(root)?;
    let bytes = serde_json::to_vec_pretty(task)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    // A scheduled task outlives the process that wrote it, and `load` treats an
    // unparsable file as "this task is not here". A power cut in the middle of a
    // plain `write` would therefore delete the task in the only way the person
    // can see: it disappears from the list. Stage and rename instead.
    let staging = root.join(format!(".{}.json.tmp", task.id));
    // `create_new`, not a plain write: the staging name is predictable, and a
    // plain create follows a pre-planted symlink — the task bytes would land
    // wherever that link points. A leftover from an interrupted write is ours
    // to remove, so one retry is enough (the shape `git_credentials.rs` uses
    // for the token file).
    write_staging_new(&staging, &bytes)?;
    match std::fs::rename(&staging, &path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&staging);
            Err(error)
        }
    }
}

/// Write the staged bytes to a path that must not exist yet, retrying once
/// past our own leftover from an interrupted write.
fn write_staging_new(staging: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = match options.open(staging) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::remove_file(staging)?;
            options.open(staging)?
        }
        Err(error) => return Err(error),
    };
    std::io::Write::write_all(&mut file, bytes)?;
    // The rename is only as durable as the bytes behind it: a power cut between
    // the write and the rename must not publish a truncated task file.
    // `sync_all` is the File's own method — not a `Write` trait member.
    file.sync_all()?;
    Ok(())
}

fn load_in(root: &std::path::Path, id: &str) -> std::io::Result<ScheduleTask> {
    let bytes = std::fs::read(task_path_in(root, id)?)?;
    serde_json::from_slice(&bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn list_in(root: &std::path::Path) -> Vec<ScheduleTask> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return out;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&p) {
            if let Ok(t) = serde_json::from_slice::<ScheduleTask>(&bytes) {
                out.push(t); // corrupt files are skipped
            }
        }
    }
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    out
}

fn remove_in(root: &std::path::Path, id: &str) -> std::io::Result<()> {
    match std::fs::remove_file(task_path_in(root, id)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Legacy direct file access.
///
/// **Test-only.** Production code goes through `atomcode_schedule::Store`,
/// which validates every task (`timing::validate`) and takes the revision
/// lock. These functions write the same files without either, so a
/// non-test caller would bypass both the validation and the concurrency
/// control — they are kept only because the store's own tests and the CLI's
/// tests use them to set up fixtures.
pub fn save(task: &ScheduleTask) -> std::io::Result<()> {
    save_in(&schedules_root(), task)
}
pub fn load(id: &str) -> std::io::Result<ScheduleTask> {
    load_in(&schedules_root(), id)
}
pub fn list() -> Vec<ScheduleTask> {
    list_in(&schedules_root())
}
pub fn remove(id: &str) -> std::io::Result<()> {
    remove_in(&schedules_root(), id)
}

/// Whether an unattended run of this task has to give up `auto`.
///
/// A scheduled run has nobody watching, and `auto` answers approval requests
/// inside the runtime — no driver sees them, so there is nothing left to
/// refuse. It therefore needs the task's explicit `allow_unattended_auto`.
pub fn auto_was_downgraded(task: &ScheduleTask) -> bool {
    task.permission_mode == "auto" && !task.allow_unattended_auto
}

/// The note a run leaves behind when it had to give up `auto`.
///
/// Shared so the two entries that run scheduled tasks — the daemon's in-process
/// runner and the CLI's — say the same thing. A task that asked for `auto` and
/// did not get it is otherwise indistinguishable from one that ran as asked,
/// and the difference is exactly "shell commands will be refused".
fn auto_downgraded_note() -> std::borrow::Cow<'static, str> {
    crate::i18n::t(crate::i18n::Msg::ScheduleAutoDowngraded)
}

/// Put [`auto_downgraded_note`] in front of whatever the run already reported.
pub fn with_auto_downgrade_note(existing: Option<String>) -> Option<String> {
    let note = auto_downgraded_note();
    Some(match existing {
        Some(text) => format!("{note}; {text}"),
        None => note.into_owned(),
    })
}

/// Next fire time (epoch secs) for simple frequencies. `Cron` returns None in
/// phase 1 (its real firing is the phase-2 OS scheduler). Uses naive local-less
/// UTC arithmetic; day/hour rollover only (no DST handling — acceptable for the
/// list display, exact firing is the OS scheduler's job in phase 2).
pub fn next_run(schedule: &Schedule, now_epoch_secs: i64) -> Option<i64> {
    fn hhmm(s: &str) -> Option<(i64, i64)> {
        let (h, m) = s.split_once(':')?;
        Some((h.parse().ok()?, m.parse().ok()?))
    }
    match schedule {
        Schedule::Interval { every_minutes } => {
            (*every_minutes > 0).then(|| now_epoch_secs + (*every_minutes as i64) * 60)
        }
        Schedule::Hourly => {
            let secs_into_hour = now_epoch_secs.rem_euclid(3600);
            Some(now_epoch_secs + (3600 - secs_into_hour))
        }
        Schedule::Daily { time } => {
            let (h, m) = hhmm(time)?;
            let day = now_epoch_secs.div_euclid(86400) * 86400;
            let target = day + h * 3600 + m * 60;
            Some(if target > now_epoch_secs {
                target
            } else {
                target + 86400
            })
        }
        Schedule::Weekly { time, .. } => {
            // Phase 1 approximation: next day-boundary match of the time; exact
            // weekday alignment is delegated to the OS scheduler (phase 2).
            let (h, m) = hhmm(time)?;
            let day = now_epoch_secs.div_euclid(86400) * 86400;
            let target = day + h * 3600 + m * 60;
            Some(if target > now_epoch_secs {
                target
            } else {
                target + 86400
            })
        }
        Schedule::Manual | Schedule::Cron { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ScheduleTask {
        ScheduleTask {
            id: "t1".into(),
            title: "Daily brief".into(),
            prompt: "summarize".into(),
            cwd: "/tmp/proj".into(),
            schedule: Schedule::Daily {
                time: "09:00".into(),
            },
            permission_mode: "plan".into(),
            allow_unattended_auto: false,
            notify: "important".into(),
            enabled: true,
            created_at: 0,
            last_run_at: None,
            last_status: None,
            follow_up: None,
        }
    }

    #[test]
    fn task_json_roundtrips() {
        let t = sample();
        let json = serde_json::to_string(&t).unwrap();
        let back: ScheduleTask = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, "t1");
        assert!(matches!(back.schedule, Schedule::Daily { .. }));
        assert_eq!(back.permission_mode, "plan");
    }

    #[test]
    fn a_task_written_before_the_flag_existed_does_not_get_auto() {
        // The field is new. A stored task that says `auto` but predates it must
        // come back with the flag off — otherwise every task somebody already
        // created would silently keep unattended `auto`.
        let json = r#"{
            "id": "old",
            "title": "Old task",
            "prompt": "do it",
            "cwd": "/tmp",
            "schedule": { "kind": "hourly" },
            "permission_mode": "auto"
        }"#;
        let task: ScheduleTask = serde_json::from_str(json).unwrap();
        assert_eq!(task.permission_mode, "auto");
        assert!(!task.allow_unattended_auto, "must default to off");
    }

    #[test]
    fn store_save_load_list_remove_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        save_in(root, &sample()).unwrap();
        assert_eq!(load_in(root, "t1").unwrap().title, "Daily brief");
        assert_eq!(list_in(root).len(), 1);
        remove_in(root, "t1").unwrap();
        assert!(list_in(root).is_empty());
    }

    #[test]
    fn store_rejects_ids_that_escape_the_schedules_dir() {
        use std::io::ErrorKind;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for bad in ["../evil", "a/b", "a\\b", "foo/../bar", "..", ""] {
            // remove/enable/disable/run and save all flow through these helpers,
            // so a crafted id must be rejected before it can touch the filesystem.
            assert_eq!(
                remove_in(root, bad).unwrap_err().kind(),
                ErrorKind::InvalidInput,
                "remove should reject id {bad:?}"
            );
            assert_eq!(
                load_in(root, bad).unwrap_err().kind(),
                ErrorKind::InvalidInput,
                "load should reject id {bad:?}"
            );
            let mut task = sample();
            task.id = bad.to_string();
            assert_eq!(
                save_in(root, &task).unwrap_err().kind(),
                ErrorKind::InvalidInput,
                "save should reject id {bad:?}"
            );
        }
        // A traversal id must not have written anything outside the store.
        assert!(!tmp.path().parent().unwrap().join("evil.json").exists());
    }

    #[test]
    fn store_accepts_slug_and_uuid_shaped_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut task = sample();
        task.id = "daily-brief_2026.01-9f8e7d6c".into();
        save_in(root, &task).unwrap();
        assert_eq!(load_in(root, &task.id).unwrap().id, task.id);
        remove_in(root, &task.id).unwrap();
    }

    #[test]
    fn next_run_daily_is_today_or_tomorrow_at_time() {
        // 2026-07-31 08:00:00 UTC = 1785657600 ; daily 09:00 → same day 09:00
        let now = 1785657600;
        let nr = next_run(
            &Schedule::Daily {
                time: "09:00".into(),
            },
            now,
        )
        .unwrap();
        assert!(nr > now && nr - now <= 24 * 3600);
    }

    #[test]
    fn next_run_cron_is_none_in_phase1() {
        assert_eq!(
            next_run(
                &Schedule::Cron {
                    expr: "0 9 * * *".into()
                },
                0
            ),
            None
        );
    }
}
