//! Keeps the CodingPlan model list current without a `/login`.
//!
//! The list in `config.toml` used to change only when the person ran `/login`,
//! so a model the server added stayed invisible and one it withdrew stayed in
//! `/model` until it failed. This row refreshes it in the background: when the
//! screen opens and the last sync is more than [`ON_OPEN`] old, and again every
//! [`WHILE_OPEN`] for a screen left open.
//!
//! A refresh is the read-only half of `/login`
//! ([`atomcode_codingplan::refresh_models`]): it never signs in and never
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

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use atomcode_codingplan::{CatalogChange, DefaultModelPolicy, RefreshOutcome};
use atomcode_config::config::Config;
use atomcode_harness::seams::{UiSvc, UserInterface};
use atomcode_i18n::screen::{t, Msg};
use atomcode_plexus::{Context, Plugin};
use atomcode_tui::plugin::{AgentClient, AgentClientSvc};
use serde_json::Value;

const ROW: &str = "tui-codingplan-refresh";

/// How old the last sync may be when the screen opens before it is refreshed:
/// opening several screens in a row asks the server once.
const ON_OPEN: Duration = Duration::from_secs(60 * 60);
/// How often a screen left open refreshes.
const WHILE_OPEN: Duration = Duration::from_secs(24 * 60 * 60);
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
            let mut interval = ON_OPEN;
            loop {
                if !atomcode_config::config::offline::is_offline_active()
                    && atomcode_codingplan::refresh_due(&user_dir, interval, SystemTime::now())
                {
                    let (path, dir) = (config_path.clone(), user_dir.clone());
                    // codingplan's client is `reqwest::blocking`, which must not
                    // run (or be dropped) on an async worker.
                    if let Ok(Some(refreshed)) =
                        tokio::task::spawn_blocking(move || refresh_once(&path, &dir)).await
                    {
                        tell(&ui, &client, refreshed).await;
                    }
                }
                interval = WHILE_OPEN;
                tokio::time::sleep(LOOK_EVERY).await;
            }
        });
        Ok(())
    }
}

/// What a refresh that landed changed.
#[derive(Debug, Default, PartialEq, Eq)]
struct Refreshed {
    change: CatalogChange,
    /// The model the file now names, when the one the person was on was
    /// withdrawn.
    switched_to: Option<String>,
}

/// Refresh the list in `config_path` against the plan held by the account in
/// `user_dir`. `None` when nothing was written.
fn refresh_once(config_path: &Path, user_dir: &Path) -> Option<Refreshed> {
    let mut prepared = Config::load(config_path).ok()?;
    let report = match atomcode_codingplan::refresh_models(&mut prepared, user_dir) {
        RefreshOutcome::Refreshed(report) => report,
        RefreshOutcome::Skipped(why) => {
            tracing::debug!(?why, "codingplan refresh skipped");
            return None;
        }
        RefreshOutcome::Failed {
            error,
            auth_expired,
        } => {
            tracing::info!(%error, auth_expired, "codingplan refresh failed");
            return None;
        }
    };
    let mut refreshed = None;
    let committed = atomcode_config::ConfigStore::new(config_path).update(|latest| {
        let before = latest.clone();
        atomcode_codingplan::merge_successful_config(
            latest,
            &prepared,
            &report,
            DefaultModelPolicy::PreservePrevious,
        )?;
        // Rewriting an unchanged file would still drop the person's comments.
        // Compared as values: the maps in `Config` iterate in no fixed order.
        if serde_json::to_value(&before)? == serde_json::to_value(&*latest)? {
            anyhow::bail!(Unchanged);
        }
        refreshed = Some(Refreshed {
            change: atomcode_codingplan::catalog_change(&before, &report),
            switched_to: switched_to(&before, latest),
        });
        Ok(())
    });
    match committed {
        Ok(_) => {}
        Err(error) if error.is::<Unchanged>() => {}
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "codingplan refresh not saved");
            return None;
        }
    }
    // Stamped on "unchanged" too: the list was checked and is current.
    if let Err(error) = atomcode_codingplan::write_last_sync_now(user_dir) {
        tracing::warn!(%error, "codingplan refresh: sync marker not written");
    }
    refreshed
}

#[derive(Debug)]
struct Unchanged;

impl std::fmt::Display for Unchanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("configuration unchanged")
    }
}

impl std::error::Error for Unchanged {}

/// The newly selected model, by display name, when a refresh moved the
/// selection.
fn switched_to(before: &Config, after: &Config) -> Option<String> {
    let now = after.effective_model_selection()?;
    if before.effective_model_selection().as_ref() == Some(&now) {
        return None;
    }
    Some(
        after
            .logical_models()
            .get(&now)
            .map(|model| model.model.clone())
            .unwrap_or(now),
    )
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

    fn selecting(model: &str) -> Config {
        let mut config = Config::default();
        config.default_provider = model.into();
        config
    }

    #[test]
    fn a_kept_selection_is_not_reported_as_switched() {
        assert_eq!(switched_to(&selecting("a"), &selecting("a")), None);
    }

    #[test]
    fn a_moved_selection_names_the_new_model() {
        assert_eq!(
            switched_to(&selecting("a"), &selecting("b")),
            Some("b".into())
        );
    }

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
    fn a_configuration_without_codingplan_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# mine\ndefault_provider = \"own\"\n").unwrap();
        assert_eq!(refresh_once(&path, dir.path()), None);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# mine\ndefault_provider = \"own\"\n"
        );
        assert!(atomcode_codingplan::read_last_sync(dir.path()).is_none());
    }
}
