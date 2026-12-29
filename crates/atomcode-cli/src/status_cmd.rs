use atomcode_config::i18n::{t, Msg};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use atomcode_codingplan::{Client, PlanType, StatusResponse};
use atomcode_config::config::{offline, Config};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct Status {
    schema_version: u8,
    version: &'static str,
    authenticated: Option<bool>,
    codingplan_status: CodingPlanStatus,
    codingplan: Option<CodingPlan>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum CodingPlanStatus {
    NotAuthenticated,
    AuthUnavailable,
    AuthExpired,
    ConfigUnavailable,
    Offline,
    Unavailable,
    NoPlan,
    Available,
}

#[derive(Serialize)]
struct CodingPlan {
    plan: String,
    expires_at: Option<String>,
    usage_window: Option<UsageWindow>,
    usage_windows: Vec<UsageWindow>,
    models: Option<Vec<String>>,
}

#[derive(Clone, Serialize)]
struct UsageWindow {
    metric: &'static str,
    window_hours: i32,
    used_percent: f64,
    resets_at: Option<String>,
    quota_exhausted: bool,
}

pub(crate) async fn run(config: Option<PathBuf>, json: bool) -> anyhow::Result<()> {
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let status = tokio::task::spawn_blocking(move || query(dirs.user(), config.as_deref())).await?;
    let mut out = io::stdout().lock();
    if json {
        writeln!(out, "{}", serde_json::to_string(&status)?)?;
    } else if let Some(plan) = status.codingplan {
        writeln!(
            out,
            "{}",
            t(Msg::CliPlanLine {
                plan: &plan.plan.escape_debug().to_string(),
                expires: &date(plan.expires_at.as_deref()),
            })
        )?;
        if plan.usage_windows.is_empty() {
            writeln!(out, "{}", t(Msg::CliQuotaWindowsReported))?;
        }
        for window in plan.usage_windows {
            let hours = window.window_hours.to_string();
            let metric = t(Msg::PlanStatusWord {
                code: window.metric,
            });
            let percent = format!("{:.2}", window.used_percent);
            let resets = date(window.resets_at.as_deref());
            let (hours, metric, percent, resets) = (&*hours, &*metric, &*percent, &*resets);
            writeln!(
                out,
                "{}",
                t(if window.quota_exhausted {
                    Msg::CliPlanWindowUsedUp {
                        hours,
                        metric,
                        percent,
                        resets,
                    }
                } else {
                    Msg::CliPlanWindow {
                        hours,
                        metric,
                        percent,
                        resets,
                    }
                })
            )?;
        }
    } else {
        writeln!(
            out,
            "{}",
            t(Msg::CliPlanStatus {
                status: &t(Msg::PlanStatusWord {
                    code: serde_json::to_value(status.codingplan_status)?
                        .as_str()
                        .unwrap_or("unknown"),
                }),
            })
        )?;
    }
    Ok(())
}

/// A date the service gave, or the word for not having one.
fn date(at: Option<&str>) -> String {
    match at {
        Some(at) => at.escape_debug().to_string(),
        None => t(Msg::PlanStatusWord { code: "unknown" }).into_owned(),
    }
}

fn query(user_dir: &Path, config: Option<&Path>) -> Status {
    use CodingPlanStatus::*;

    let report = |authenticated, codingplan_status, codingplan| Status {
        schema_version: 1,
        version: env!("CARGO_PKG_VERSION"),
        authenticated,
        codingplan_status,
        codingplan,
    };
    match atomcode_auth::get_stored_auth_checked(user_dir) {
        Ok(None) => return report(Some(false), NotAuthenticated, None),
        Err(_) => return report(None, AuthUnavailable, None),
        Ok(Some(_)) => {}
    }
    match is_offline(config) {
        Ok(true) => return report(Some(true), Offline, None),
        Err(_) => return report(Some(true), ConfigUnavailable, None),
        Ok(false) => {}
    }
    let fetch = Client::from_stored_auth(user_dir)
        .and_then(|client| client.status_v2().map(|status| (client, status)));
    let (client, status) = match fetch {
        Ok(value) => value,
        Err(error) if atomcode_codingplan::is_auth_expired(&error) => {
            return report(Some(false), AuthExpired, None);
        }
        Err(_) => return report(Some(true), Unavailable, None),
    };
    let Some(mut plan) = plan_status(status) else {
        return report(Some(true), NoPlan, None);
    };
    if let Some(tier) = PlanType::from_plan_name(&plan.plan) {
        if let Ok(entries) = client.list_models_v3(tier) {
            let mut models: Vec<_> = entries
                .into_iter()
                .filter(|model| model.plan_available && !model.display_model_name.is_empty())
                .map(|model| model.display_model_name)
                .collect();
            models.sort();
            models.dedup();
            plan.models = Some(models);
        }
    }
    report(Some(true), Available, Some(plan))
}

fn is_offline(config: Option<&Path>) -> anyhow::Result<bool> {
    if let Some(mode) =
        offline::offline_from_env(std::env::var(offline::ATOMCODE_OFFLINE_ENV).ok().as_deref())
    {
        return Ok(mode == offline::OfflineMode::On);
    }
    #[derive(Deserialize)]
    struct NetworkConfig {
        #[serde(default)]
        offline_mode: offline::OfflineMode,
    }
    let path = config
        .map(Path::to_path_buf)
        .unwrap_or_else(Config::default_path);
    match std::fs::read_to_string(path) {
        Ok(source) => {
            Ok(toml::from_str::<NetworkConfig>(&source)?.offline_mode == offline::OfflineMode::On)
        }
        Err(error) if config.is_none() && error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn plan_status(status: StatusResponse) -> Option<CodingPlan> {
    let plan = status.codingplan_free?;
    let mut usage_windows: Vec<_> = status
        .rate_limit_windows
        .into_iter()
        .filter(|window| window.show_enable == 1)
        .map(|window| UsageWindow {
            metric: "calls",
            window_hours: window.window_hours.max(0),
            used_percent: used_percent(window.usage_percent, window.calls_used, window.call_limit),
            resets_at: non_empty(window.reset_at),
            quota_exhausted: window.quota_exhausted,
        })
        .collect();
    usage_windows.sort_by_key(|window| {
        if window.window_hours > 0 {
            window.window_hours
        } else {
            i32::MAX
        }
    });
    if !usage_windows.iter().any(|window| window.window_hours > 0) {
        if let Some(usage) = status.current_usage.filter(|usage| !usage.placeholder) {
            usage_windows.insert(
                0,
                UsageWindow {
                    metric: "tokens",
                    window_hours: usage.window_hours.max(0),
                    used_percent: used_percent(
                        usage.usage_percent,
                        usage.window_tokens_used,
                        usage.window_token_limit,
                    ),
                    resets_at: non_empty(usage.reset_at),
                    quota_exhausted: status.window_quota_exhausted,
                },
            );
        }
    }
    Some(CodingPlan {
        plan: plan.plan_name,
        expires_at: non_empty(plan.expires_at).or_else(|| status.expires_at.and_then(non_empty)),
        usage_window: usage_windows.first().cloned(),
        usage_windows,
        models: None,
    })
}

fn non_empty(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

fn used_percent(reported: f64, used: i64, limit: i64) -> f64 {
    let value = if reported.is_finite() && reported > 0.0 {
        reported
    } else if limit > 0 {
        used.max(0) as f64 * 100.0 / limit as f64
    } else {
        0.0
    };
    value.clamp(0.0, 100.0)
}
