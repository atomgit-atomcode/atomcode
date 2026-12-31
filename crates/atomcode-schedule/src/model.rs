//! Adapter for lead-only model tools; all writes remain in Service.
use crate::service::{Mutation, Service};
use atomcode_capabilities::tools::automation::AutomationService;
use atomcode_config::schedule::ScheduleTask;
use serde_json::{json, Value};
use std::path::Path;
fn scoped(cwd: &str, working_dir: &Path) -> anyhow::Result<()> {
    if std::fs::canonicalize(cwd)? != std::fs::canonicalize(working_dir)? {
        anyhow::bail!("automation belongs to another project");
    }
    Ok(())
}
impl AutomationService for Service {
    fn call(
        &self,
        operation: &str,
        args: Value,
        working_dir: &Path,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        self.model_call(operation, args, working_dir, cancel)
            .map_err(|e| format!("{e:#}"))
    }
}
impl Service {
    fn model_call(
        &self,
        operation: &str,
        args: Value,
        working_dir: &Path,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> anyhow::Result<Value> {
        if operation == "follow_up_launch" {
            if cancel.is_cancelled() {
                anyhow::bail!("follow-up dispatch cancelled");
            }
            let task: ScheduleTask = serde_json::from_value(args["task"].clone())?;
            if task.follow_up.is_none()
                || !matches!(task.schedule, atomcode_config::schedule::Schedule::Manual)
            {
                anyhow::bail!("follow-up dispatcher only accepts explicit one-shot tasks");
            }
            let definition = self.store.put(&task, None)?;
            if cancel.is_cancelled() {
                anyhow::bail!("follow-up dispatch cancelled before launch");
            }
            return Ok(serde_json::to_value(self.launch(
                &task.id,
                &task.id,
                &definition.revision,
            )?)?);
        }
        if operation == "follow_up_history" {
            if let Some(id) = args["id"].as_str() {
                let entry = self.inspect(id)?;
                return Ok(
                    json!({"entry":entry,"admission":self.launch_receipt(id)?,"history":self.store.history_page(id,None,50)?}),
                );
            }
            let mut definitions = self.store.list()?;
            definitions.sort_by_key(|d| std::cmp::Reverse(d.task.created_at));
            let mut entries = Vec::new();
            for definition in definitions.into_iter().take(20) {
                entries.push(json!({"entry":self.inspect(&definition.task.id)?,"admission":self.launch_receipt(&definition.task.id)?}));
            }
            return Ok(json!(entries));
        }
        if operation == "schedule_list" {
            let entries = self
                .catalog()?
                .into_iter()
                .filter(|entry| scoped(&entry.definition.task.cwd, working_dir).is_ok())
                .collect::<Vec<_>>();
            return Ok(json!({"host_time":chrono::Local::now().to_rfc3339(),"tasks":entries}));
        }
        let mutation = match operation {
            "schedule_create" => {
                let mut task: ScheduleTask = serde_json::from_value(json!({
                    "id":uuid::Uuid::new_v4().to_string(),"title":args["title"],"prompt":args["prompt"],"schedule":args["schedule"],
                    "cwd":working_dir,"permission_mode":args.get("permission_mode").cloned().unwrap_or(json!("plan"))
                }))?;
                task.cwd = atomcode_capabilities::pathnorm::canonicalize(working_dir)?
                    .to_string_lossy()
                    .into_owned();
                if task.permission_mode == "auto" {
                    anyhow::bail!("choose plan or accept_edits for a new automation");
                }
                Mutation::Create { task }
            }
            "schedule_update" => {
                let mut task: ScheduleTask = serde_json::from_value(args["task"].clone())?;
                scoped(&task.cwd, working_dir)?;
                scoped(&self.store.get(&task.id)?.task.cwd, working_dir)?;
                // The model may not manage the unattended-`auto` allowance: the
                // tool's schema does not carry it (and `schedule_create`
                // refuses `auto` outright), so a task that had it would silently
                // lose it on **any** edit the model makes — renaming a task
                // would turn the permission back off. Keep what is stored; the
                // person who granted it is the one who takes it back, through
                // the CLI or the panel.
                //
                // A read failure is propagated rather than ignored: keeping the
                // model's value would mean *keeping* the field it cannot
                // legitimately set, which is the opposite of what this is for.
                let current = self.store.get(&task.id)?;
                task.allow_unattended_auto = current.task.allow_unattended_auto;
                // `auto` is refused here for the same reason `schedule_create`
                // refuses it: the allowance and the mode are two different
                // fields, decided by two different people. Without this the
                // model could take a task that *has* the allowance and switch
                // its mode to `auto` — one edit, and the task runs shell
                // unattended with nobody there to refuse. The person who
                // granted the allowance never chose the mode.
                if task.permission_mode == "auto" {
                    anyhow::bail!("choose plan or accept_edits for an automation");
                }
                Mutation::Update {
                    task,
                    expected: args["expected"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("expected revision is required"))?
                        .into(),
                }
            }
            "schedule_delete" => {
                let id = args["id"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("task id is required"))?;
                scoped(&self.store.get(id)?.task.cwd, working_dir)?;
                Mutation::Delete {
                    id: id.into(),
                    expected: args["expected"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("expected revision is required"))?
                        .into(),
                }
            }
            _ => anyhow::bail!("unknown automation operation"),
        };
        Ok(serde_json::to_value(self.apply_if(
            &uuid::Uuid::new_v4().to_string(),
            &mutation,
            || cancel.is_cancelled(),
        )?)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_tools_share_catalog_and_revisions_but_cannot_edit_another_project() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let service = Service::new(crate::Store::new(root.path()), None);
        let cancel = tokio_util::sync::CancellationToken::new();
        let created=service.call("schedule_create",json!({"title":"Review","prompt":"Review changes","schedule":{"kind":"daily","time":"09:00"}}),project.path(),&cancel).unwrap();
        let task = created["entry"]["task"].clone();
        let revision = created["entry"]["revision"].clone();
        assert_eq!(
            service
                .call("schedule_list", json!({}), project.path(), &cancel)
                .unwrap()["tasks"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            service
                .call("schedule_list", json!({}), other.path(), &cancel)
                .unwrap()["tasks"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        assert!(service
            .call(
                "schedule_delete",
                json!({"id":task["id"],"expected":revision}),
                other.path(),
                &cancel
            )
            .is_err());
        let mut changed = task.clone();
        changed["title"] = json!("Edited");
        service
            .call(
                "schedule_update",
                json!({"task":changed,"expected":revision}),
                project.path(),
                &cancel,
            )
            .unwrap();
        assert!(service
            .call(
                "schedule_update",
                json!({"task":task,"expected":revision}),
                project.path(),
                &cancel
            )
            .is_err());
    }

    /// The model may not manage the unattended-`auto` allowance, so it must not
    /// be able to clear it either.
    ///
    /// The tool's schema does not carry the field, so every model edit arrives
    /// without it. Without the carry-over, renaming a task would turn the
    /// permission back off — the model would be able to revoke a decision it
    /// was never allowed to make, and the person who granted it would not know.
    #[test]
    fn a_model_edit_keeps_the_stored_unattended_auto_allowance() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let service = Service::new(crate::Store::new(root.path()), None);
        let cancel = tokio_util::sync::CancellationToken::new();

        let created = service
            .call(
                "schedule_create",
                json!({"title":"Review","prompt":"Review changes","schedule":{"kind":"daily","time":"09:00"}}),
                project.path(),
                &cancel,
            )
            .unwrap();
        let task = created["entry"]["task"].clone();
        let revision = created["entry"]["revision"].clone();

        // Grant the allowance the way the panel does — through the store. The
        // model tool cannot grant it: `schedule_create` refuses `auto`, and
        // `schedule_update`'s schema does not carry the field.
        let mut granted = task.clone();
        granted["allow_unattended_auto"] = json!(true);
        let mut task_value: ScheduleTask = serde_json::from_value(granted).unwrap();
        task_value.cwd = std::fs::canonicalize(project.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let stored = service
            .store
            .put(&task_value, Some(revision.as_str().unwrap()))
            .unwrap();
        let revision = stored.revision.clone();

        // Now an edit that carries no such field — what the model always sends.
        let mut renamed = task.clone();
        renamed["title"] = json!("Renamed");
        let edited = service
            .call(
                "schedule_update",
                json!({"task":renamed,"expected":revision}),
                project.path(),
                &cancel,
            )
            .unwrap();
        assert_eq!(
            edited["entry"]["task"]["allow_unattended_auto"],
            json!(true),
            "a model edit must not revoke the allowance"
        );
    }

    /// The model may not switch a task to `auto` either.
    ///
    /// The allowance and the mode are two separate fields, decided by two
    /// different people. Without this, a task that *has* the allowance could be
    /// switched to `auto` by one model edit — and the person who granted the
    /// allowance never chose the mode.
    #[test]
    fn a_model_edit_may_not_switch_a_task_to_auto() {
        let root = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let service = Service::new(crate::Store::new(root.path()), None);
        let cancel = tokio_util::sync::CancellationToken::new();

        let created = service
            .call(
                "schedule_create",
                json!({"title":"Review","prompt":"Review changes","schedule":{"kind":"daily","time":"09:00"}}),
                project.path(),
                &cancel,
            )
            .unwrap();
        let task = created["entry"]["task"].clone();
        let revision = created["entry"]["revision"].clone();

        let mut switched = task.clone();
        switched["permission_mode"] = json!("auto");
        let refused = service.call(
            "schedule_update",
            json!({"task":switched,"expected":revision}),
            project.path(),
            &cancel,
        );
        assert!(
            refused.is_err(),
            "the model may not switch a task to `auto`"
        );
    }
}
