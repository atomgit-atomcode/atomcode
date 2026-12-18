use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{bail, Result};
use atomcode_config::{config::Config, provider_edit, ConfigStore};
use clap::Subcommand;
use serde::Serialize;

#[derive(Subcommand)]
pub(crate) enum ModelCli {
    /// List configured selection IDs, including custom providers.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show the configured default, independent of running sessions.
    Current {
        #[arg(long)]
        json: bool,
    },
    /// Save an exact selection ID from model list as the default.
    Set {
        id: String,
        #[arg(long)]
        json: bool,
    },
}

// Project only public profile fields. Never serialize accounts or resolved credentials.
#[derive(Serialize)]
struct Model {
    id: String,
    account: String,
    model: String,
    context_window: usize,
    reasoning_effort: Option<String>,
    reasoning_effort_levels: Option<Vec<String>>,
    is_default: bool,
}

pub(crate) fn handle(command: ModelCli, path: Option<PathBuf>) -> Result<()> {
    let list = matches!(command, ModelCli::List { .. });
    let explicit = path.is_some();
    let path = path.unwrap_or_else(Config::default_path);
    let (config, json) = match command {
        ModelCli::Set { id, json } => {
            let commit = ConfigStore::new(path)
                .update_document_with_snapshot(|doc, snapshot| {
                    let Some(snapshot) = snapshot else {
                        bail!("Missing configuration");
                    };
                    // ConfigStore isolates malformed legacy providers. The read-only
                    // commands use strict parsing, so refuse an unreadable result.
                    if !snapshot.config.quarantined_providers.is_empty() {
                        bail!("Invalid provider configuration");
                    }
                    snapshot.config.resolve_model(Some(&id))?;
                    provider_edit::set_default_model(doc, Some(&id));
                    Ok(())
                })
                .map_err(|_| anyhow::anyhow!("Cannot save default model. Check the selection ID, provider configuration and file permissions."))?;
            (commit.snapshot.config, json)
        }
        ModelCli::List { json } | ModelCli::Current { json } => {
            let config = if !explicit && !path.try_exists()? {
                Config::default()
            } else {
                Config::load_strict(&path)
                    .map_err(|_| anyhow::anyhow!("Cannot read or parse model configuration"))?
            };
            (config, json)
        }
    };
    let current = config.effective_model_selection();
    let mut models: Vec<_> = config
        .logical_models()
        .into_iter()
        .map(|(id, profile)| Model {
            is_default: current.as_ref() == Some(&id),
            id,
            account: profile.account,
            model: profile.model,
            context_window: profile.context_window,
            reasoning_effort: profile.reasoning_effort,
            reasoning_effort_levels: profile.reasoning_effort_levels,
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    let mut out = io::stdout().lock();
    if !list {
        models.retain(|m| m.is_default);
        if current.is_some() && models.is_empty() {
            bail!("Configured default model is missing from the catalog");
        }
    }
    if json {
        let report = if list {
            serde_json::json!({"schema_version":1, "models":models})
        } else {
            serde_json::json!({"schema_version":1, "model":models.first()})
        };
        writeln!(out, "{report}")?;
    } else if models.is_empty() {
        writeln!(
            out,
            "{}",
            if list {
                "No configured models."
            } else {
                "No default model."
            }
        )?;
    } else {
        for m in models {
            writeln!(
                out,
                "{} {}\t{}\t{}\tcontext={}\teffort={}",
                if m.is_default { "*" } else { " " },
                m.id.escape_debug(),
                m.account.escape_debug(),
                m.model.escape_debug(),
                m.context_window,
                m.reasoning_effort
                    .as_deref()
                    .unwrap_or("default")
                    .escape_debug()
            )?;
        }
    }
    Ok(())
}
