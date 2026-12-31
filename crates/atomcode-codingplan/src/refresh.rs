//! Shared blocking background refresh for the TUI and daemon.
use crate::{CatalogChange, Client, DefaultModelPolicy, RefreshOutcome, SetupReport};
use anyhow::Result;
use atomcode_config::config::Config;
use atomcode_config::i18n::{t, Msg};
use std::{
    path::Path,
    time::{Duration, SystemTime},
};

#[derive(Clone, Copy)]
pub enum Schedule {
    Startup,
    Periodic,
}

fn due(config: &Config, user_dir: &Path, schedule: Schedule) -> bool {
    let interval = match schedule {
        Schedule::Startup if crate::setup::codingplan_model_names(config, &[]).is_empty() => {
            return true
        }
        Schedule::Startup => Duration::from_secs(3600),
        Schedule::Periodic => Duration::from_secs(24 * 3600),
    };
    crate::refresh_due(user_dir, interval, SystemTime::now())
}

/// What a refresh that landed changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Refreshed {
    pub change: CatalogChange,
    /// The model the file now names, when the one the person was on was
    /// withdrawn.
    pub switched_to: Option<String>,
}

/// No login or claim. The token and account id come from the same auth snapshot.
pub fn sync_catalog(
    config_path: &Path,
    user_dir: &Path,
    schedule: Schedule,
) -> Result<Option<Refreshed>> {
    if atomcode_config::config::offline::is_offline_active()
        || !atomcode_auth::is_logged_in(user_dir)
    {
        return Ok(None);
    }
    let mut prepared = Config::load(config_path)?;
    if !due(&prepared, user_dir, schedule) {
        return Ok(None);
    }
    let session = atomcode_auth::get_valid_auth_session(user_dir)?;
    let client = Client::with_token(session.access_token)?;
    match crate::setup::fetch_catalog(&mut prepared, user_dir, &client) {
        RefreshOutcome::Skipped(_) => Ok(None),
        RefreshOutcome::Failed { error, .. } => anyhow::bail!("{error}"),
        RefreshOutcome::Refreshed(report) => {
            persist(config_path, user_dir, &prepared, &report, &session.user_id)
        }
    }
}

fn persist(
    config_path: &Path,
    user_dir: &Path,
    prepared: &Config,
    report: &SetupReport,
    user_id: &str,
) -> Result<Option<Refreshed>> {
    let mut refreshed = None;
    let committed = atomcode_config::ConfigStore::new(config_path).update(|latest| {
        let before = latest.clone();
        crate::merge_successful_config(
            latest,
            prepared,
            report,
            DefaultModelPolicy::PreservePrevious,
        )?;
        // Recheck after the network calls, while holding the config writer lock.
        anyhow::ensure!(
            atomcode_auth::current_user(user_dir).is_some_and(|user| user.id == user_id),
            t(Msg::PlanCodingplanAccountChangedDuringRefresh)
        );
        if serde_json::to_value(&before)? == serde_json::to_value(&*latest)? {
            anyhow::bail!(Unchanged);
        }
        refreshed = Some(Refreshed {
            change: crate::catalog_change(&before, report),
            switched_to: switched_to(&before, latest),
        });
        Ok(())
    });
    if let Err(error) = committed {
        if !error.is::<Unchanged>() {
            return Err(error);
        }
    }
    // A marker failure must not suppress a TUI reload after a committed switch.
    if let Err(error) = crate::write_last_sync_now(user_dir) {
        if refreshed.is_none() {
            return Err(error.into());
        }
    }
    Ok(refreshed)
}

#[derive(Debug)]
struct Unchanged;

impl std::fmt::Display for Unchanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&t(Msg::PlanConfigurationUnchanged))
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

#[cfg(test)]
mod tests {
    use super::*;
    fn sign_in(dir: &Path, id: &str) {
        let auth = serde_json::from_value(serde_json::json!({"access_token":"test","token_type":"Bearer","user":{"id":id,"username":id}})).unwrap();
        atomcode_auth::save_auth(dir, &auth).unwrap();
    }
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
    fn startup_sync_persists_a_first_install_and_keeps_the_chosen_model() {
        let temp = tempfile::tempdir().unwrap();
        let config_path = temp.path().join("config.toml");
        let user_dir = temp.path().join("user");
        std::fs::create_dir_all(&user_dir).unwrap();
        sign_in(&user_dir, "a");
        let initial: Config = serde_json::from_value(serde_json::json!({
            "default_model": "mine",
            "provider_accounts": {
                "Mine": { "provider": "openai", "base_url": "https://example.invalid/v1" }
            },
            "models": {
                "mine": { "account": "Mine", "model": "Qwen4", "context_window": 128000 }
            }
        }))
        .unwrap();
        initial.save(&config_path).unwrap();

        // The plan is already in force; startup installs the served list without
        // claiming it.
        let status: crate::StatusResponse = serde_json::from_value(serde_json::json!({
            "codingplan_free": { "plan_name": "CodingPlan Pro" }
        }))
        .unwrap();
        let mut prepared = initial.clone();
        let report = match crate::setup::install_models(
            &mut prepared,
            status,
            vec![
                crate::ModelEntry {
                    display_model_name: "GLM-5.3".into(),
                    reasoning_effort_levels: Some(vec!["low".into(), "high".into()]),
                    plan_available: true,
                    ..Default::default()
                },
                crate::ModelEntry {
                    display_model_name: "qwen-x".into(),
                    plan_available: true,
                    ..Default::default()
                },
            ],
            crate::PlanType::Pro,
            "theo".into(),
        ) {
            crate::RefreshOutcome::Refreshed(report) => report,
            other => panic!("served list must install: {other:?}"),
        };

        sign_in(&user_dir, "b");
        assert!(persist(&config_path, &user_dir, &prepared, &report, "a").is_err());
        assert!(crate::read_last_sync(&user_dir).is_none());
        assert!(!Config::load(&config_path)
            .unwrap()
            .logical_models()
            .contains_key("AtomGit-GLM-5.3"));
        sign_in(&user_dir, "a");
        assert!(persist(&config_path, &user_dir, &prepared, &report, "a")
            .unwrap()
            .is_some());

        let saved = Config::load(&config_path).unwrap();
        assert!(!due(&saved, &user_dir, Schedule::Startup));
        assert!(!due(&saved, &user_dir, Schedule::Periodic));
        // A missing catalogue takes precedence over even a fresh marker.
        assert!(due(&initial, &user_dir, Schedule::Startup));
        let models = saved.logical_models();
        assert!(
            models.contains_key("AtomGit-GLM-5.3"),
            "startup sync installs glm5.3: {models:?}"
        );
        assert_eq!(
            saved.effective_model_selection().as_deref(),
            Some("mine"),
            "the person's own selection must survive a startup sync"
        );
        assert!(
            crate::read_last_sync(&user_dir).is_some(),
            "a persisted sync is stamped"
        );
    }

    #[test]
    fn an_unchanged_startup_sync_keeps_the_config_file_and_its_comments() {
        let temp = tempfile::tempdir().unwrap();
        let config_path = temp.path().join("config.toml");
        let user_dir = temp.path().join("user");
        std::fs::create_dir_all(&user_dir).unwrap();
        sign_in(&user_dir, "a");
        let initial: Config = serde_json::from_value(serde_json::json!({
            "default_model": "mine",
            "provider_accounts": {
                "Mine": { "provider": "openai", "base_url": "https://example.invalid/v1" }
            },
            "models": {
                "mine": { "account": "Mine", "model": "Qwen4", "context_window": 128000 }
            }
        }))
        .unwrap();
        let status: crate::StatusResponse = serde_json::from_value(serde_json::json!({
            "codingplan_free": { "plan_name": "CodingPlan Pro" }
        }))
        .unwrap();
        let served = || {
            vec![crate::ModelEntry {
                display_model_name: "GLM-5.3".into(),
                reasoning_effort_levels: Some(vec!["low".into(), "high".into()]),
                plan_available: true,
                ..Default::default()
            }]
        };
        let install = |config: &mut Config| match crate::setup::install_models(
            config,
            status.clone(),
            served(),
            crate::PlanType::Pro,
            "theo".into(),
        ) {
            crate::RefreshOutcome::Refreshed(report) => report,
            other => panic!("served list must install: {other:?}"),
        };

        // First startup: the file gets the folded catalogue.
        let mut prepared = initial.clone();
        let report = install(&mut prepared);
        assert!(persist(&config_path, &user_dir, &prepared, &report, "a")
            .unwrap()
            .is_some());

        let mut config = Config::load(&config_path).unwrap();
        let key = config
            .models
            .keys()
            .find(|k| k.starts_with("AtomGit"))
            .unwrap()
            .clone();
        assert!(
            config.update_selection_reasoning(&key, |r| *r.reasoning_effort = Some("high".into()))
        );
        config.save(&config_path).unwrap();
        assert_eq!(
            Config::load(&config_path).unwrap().models[&key]
                .reasoning_effort
                .as_deref(),
            Some("high")
        );
        // Keep a comment in the file the first sync wrote.
        let commented = format!(
            "# my notes survive\n{}",
            std::fs::read_to_string(&config_path).unwrap()
        );
        std::fs::write(&config_path, &commented).unwrap();

        // A later startup is served the same list: it must leave the file
        // exactly as it is, comment included.
        let mut prepared = Config::load(&config_path).unwrap();
        let report = install(&mut prepared);
        assert!(
            persist(&config_path, &user_dir, &prepared, &report, "a")
                .unwrap()
                .is_none(),
            "an unchanged catalogue must not be written again"
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap(),
            commented,
            "an unchanged sync keeps the person's comments"
        );
        assert!(
            crate::read_last_sync(&user_dir).is_some(),
            "an unchanged sync is still stamped"
        );
    }
}
