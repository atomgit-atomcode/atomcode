//! Keeps the CodingPlan model list current without a `/login`.
//!
//! The list in `config.toml` used to change only when the person ran `/login`,
//! so a model the server added stayed invisible and one it withdrew stayed in
//! `/model` until it failed. This row refreshes it in the background: when the
//! screen opens with a missing or stale catalogue, then daily.
//!
//! A refresh is the read-only half of `/login`
//! ([`atomcode_codingplan::refresh::sync_catalog`]): it never signs in and never
//! claims a plan, it asks about the plan the account already holds, and it
//! keeps the person's model while that model is still served. Anything that
//! stops it — offline, signed out, no plan in force, a failed request — is
//! silent and leaves the file alone; the next opening tries again.
//!
//! The screen is told only when the list changed. `/model` reads the file
//! each time it opens, so a new model is there without touching the runtime;
//! the runtime is reloaded only when the model it runs was withdrawn, and a
//! reload refused because a task is running says so instead of interrupting
//! the task.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use atomcode_codingplan::refresh::{sync_catalog, Refreshed, Schedule};
#[cfg(test)]
use atomcode_codingplan::CatalogChange;
use atomcode_harness::seams::{UiSvc, UserInterface};
use atomcode_i18n::screen::{t, Msg};
use atomcode_plexus::{Context, Plugin};
use atomcode_tui::plugin::{AgentClient, AgentClientSvc};
use serde_json::Value;

const ROW: &str = "tui-codingplan-refresh";

/// How often a screen left open looks at the sync marker. Reading it is a file
/// read; only a due refresh reaches the network.
const LOOK_EVERY: Duration = Duration::from_secs(60 * 60);

pub(crate) fn row_layer() -> String {
    format!("[[insert]]\nname = \"{ROW}\"\n")
}

pub(crate) struct CodingPlanRefreshRow {
    pub config_path: PathBuf,
}

#[async_trait]
impl Plugin for CodingPlanRefreshRow {
    fn name(&self) -> &'static str {
        ROW
    }

    fn description(&self) -> &'static str {
        "keeps the CodingPlan model list current in the background"
    }

    async fn apply(&self, ctx: &Context, _: &Value) -> Result<(), String> {
        let ui = ctx.require::<UiSvc>().map_err(|e| e.to_string())?;
        let client = ctx.require::<AgentClientSvc>().map_err(|e| e.to_string())?;
        let config_path = self.config_path.clone();
        let user_dir = atomcode_coding::config::product_dirs_from_env()
            .user()
            .to_path_buf();
        tokio::spawn(async move {
            let mut schedule = Schedule::Startup;
            loop {
                if !atomcode_config::config::offline::is_offline_active() {
                    let (path, dir) = (config_path.clone(), user_dir.clone());
                    // codingplan's client is `reqwest::blocking`, which must not
                    // run (or be dropped) on an async worker.
                    match tokio::task::spawn_blocking(move || sync_catalog(&path, &dir, schedule))
                        .await
                    {
                        Ok(Ok(Some(refreshed))) => tell(&ui, &client, refreshed).await,
                        Ok(Ok(None)) => {}
                        Ok(Err(error)) => tracing::warn!(%error, "CodingPlan refresh failed"),
                        Err(error) => tracing::warn!(%error, "CodingPlan refresh task failed"),
                    }
                }
                schedule = Schedule::Periodic;
                tokio::time::sleep(LOOK_EVERY).await;
            }
        });
        Ok(())
    }
}

/// Tell the screen, in one line, what changed and, when the running model was
/// withdrawn, move the runtime onto the one the file now names.
async fn tell(ui: &Arc<dyn UserInterface>, client: &AgentClient, refreshed: Refreshed) {
    let reloaded = match &refreshed.switched_to {
        Some(_) => Some(reload(client).await),
        None => None,
    };
    if let Some(line) = notice(&refreshed, reloaded) {
        ui.say(&line);
    }
}

/// How the reload onto a newly selected model went.
#[derive(Debug, PartialEq, Eq)]
enum Reloaded {
    Done,
    /// A running task refused it rather than being cut off.
    AfterTask,
    Failed(String),
}

async fn reload(client: &AgentClient) -> Reloaded {
    let Some(control) = client.control() else {
        return Reloaded::AfterTask;
    };
    match control
        .call(atomcode_host_api::HostCommand::Reload {
            session: client.root(),
        })
        .await
    {
        Ok(_) => Reloaded::Done,
        Err(atomcode_host_api::HostError::Busy { .. }) => Reloaded::AfterTask,
        Err(error) => {
            tracing::info!(?error, "codingplan refresh: reload failed");
            Reloaded::Failed(match error {
                atomcode_host_api::HostError::Failed { message } => message,
                other => format!("{other:?}"),
            })
        }
    }
}

/// The line a refresh puts on screen; `None` when there is nothing to say.
/// `reloaded` is how the reload onto a newly selected model went.
fn notice(refreshed: &Refreshed, reloaded: Option<Reloaded>) -> Option<String> {
    let models = t(Msg::ListJoiner);
    let mut parts = Vec::new();
    if !refreshed.change.added.is_empty() {
        let models = refreshed.change.added.join(&models);
        parts.push(t(Msg::CpRefreshAdded { models: &models }).into_owned());
    }
    if !refreshed.change.removed.is_empty() {
        let models = refreshed.change.removed.join(&models);
        parts.push(t(Msg::CpRefreshRemoved { models: &models }).into_owned());
    }
    if let Some(to) = &refreshed.switched_to {
        parts.push(t(Msg::CpRefreshSwitched { to }).into_owned());
        match reloaded {
            Some(Reloaded::AfterTask) => parts.push(t(Msg::CpRefreshReloadAfterTask).into_owned()),
            Some(Reloaded::Failed(error)) => {
                parts.push(t(Msg::CpRefreshReloadFailed { error: &error }).into_owned())
            }
            Some(Reloaded::Done) | None => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    let detail = parts.join(&t(Msg::CpRefreshDetailJoiner));
    Some(t(Msg::CpRefreshUpdated { detail: &detail }).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refresh_says_what_changed_in_one_line() {
        let refreshed = Refreshed {
            change: CatalogChange {
                added: vec!["qwen-4".into(), "glm-6".into()],
                removed: vec!["kimi-k2".into()],
            },
            switched_to: Some("qwen-4".into()),
        };
        let busy = notice(&refreshed, Some(Reloaded::AfterTask)).unwrap();
        assert!(!busy.contains('\n'), "{busy}");
        for said in ["qwen-4", "glm-6", "kimi-k2", "/reload"] {
            assert!(busy.contains(said), "{busy}");
        }
        assert!(!notice(&refreshed, Some(Reloaded::Done))
            .unwrap()
            .contains("/reload"));
        let failed = notice(&refreshed, Some(Reloaded::Failed("no gateway".into()))).unwrap();
        assert!(
            failed.contains("no gateway") && !failed.contains("/reload"),
            "{failed}"
        );
        assert_eq!(notice(&Refreshed::default(), None), None);
    }

    #[test]
    fn signed_out_refresh_does_not_write_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# mine\ndefault_provider = \"own\"\n").unwrap();
        assert_eq!(
            sync_catalog(&path, dir.path(), Schedule::Startup).unwrap(),
            None
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# mine\ndefault_provider = \"own\"\n"
        );
        assert!(atomcode_codingplan::read_last_sync(dir.path()).is_none());
    }
}
