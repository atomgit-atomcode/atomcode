use std::sync::Arc;

use async_trait::async_trait;
use atomcode_coding::cc_hooks::HookConfig;
use atomcode_coding::{
    AccountUsage, DayUse, Entitlement, ModelSeries, ModelUse, PluginHookSource, RateLimitWindow,
    RateLimitWindowSource,
};

#[derive(Debug, Default)]
pub struct InstalledPluginHookSource;

impl PluginHookSource for InstalledPluginHookSource {
    fn skill_dirs(
        &self,
        project: &std::path::Path,
    ) -> Option<Vec<atomcode_capabilities::skills::TemplateDirectory>> {
        Some(gather_plugin_skill_dirs_for(project))
    }

    fn load(&self, project: &std::path::Path) -> Result<Vec<HookConfig>, String> {
        atomcode_capabilities::plugin::hook_trust::ensure_migrated(
            &atomcode_coding::config::product_dirs_from_env(),
        );
        Ok(
            atomcode_capabilities::plugin::loader::installed_plugin_cc_hooks_for(
                &atomcode_coding::config::product_dirs_from_env(),
                project,
            )
            .into_iter()
            .filter_map(|hook| {
                HookConfig::from_plugin_spec(
                    &hook.event,
                    hook.matcher,
                    hook.command,
                    hook.timeout_secs,
                    hook.plugin_root,
                )
                .map(|config| config.with_args(hook.args))
            })
            .collect(),
        )
    }
}

pub fn installed_plugin_hook_source() -> Arc<dyn PluginHookSource> {
    Arc::new(InstalledPluginHookSource)
}

pub fn gather_plugin_skill_dirs() -> Vec<atomcode_capabilities::skills::TemplateDirectory> {
    let working_dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    gather_plugin_skill_dirs_for(&working_dir)
}

pub fn gather_plugin_skill_dirs_for(
    working_dir: &std::path::Path,
) -> Vec<atomcode_capabilities::skills::TemplateDirectory> {
    atomcode_capabilities::plugin::loader::installed_plugin_skill_dirs(
        &atomcode_coding::config::product_dirs_from_env(),
        working_dir,
    )
}

#[derive(Debug, Default)]
pub struct CodingPlanRateLimitSource;

#[async_trait]
impl RateLimitWindowSource for CodingPlanRateLimitSource {
    fn applies_to(&self, base_url: &str) -> bool {
        atomcode_capabilities::provider::is_atomgit_gateway(base_url)
    }

    fn account_id(&self) -> Option<String> {
        atomcode_auth::get_stored_auth(atomcode_coding::config::product_dirs_from_env().user())
            .map(|auth| auth.user.id)
            .filter(|id| !id.is_empty())
    }

    async fn fetch_windows(&self) -> Result<Vec<RateLimitWindow>, String> {
        tokio::task::spawn_blocking(|| {
            let client = atomcode_codingplan::Client::from_stored_auth(
                atomcode_coding::config::product_dirs_from_env().user(),
            )
            .map_err(|error| error.to_string())?;
            let status = client.status_v2().map_err(|error| error.to_string())?;
            Ok(status
                .rate_limit_windows
                .into_iter()
                .map(window_from)
                .collect())
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// The plan behind the windows — the same `status_v2` the windows come
    /// from, asked a second time (see the trait's own note on why).
    async fn fetch_plan(&self) -> Result<Option<Entitlement>, String> {
        tokio::task::spawn_blocking(|| {
            let client = atomcode_codingplan::Client::from_stored_auth(
                atomcode_coding::config::product_dirs_from_env().user(),
            )
            .map_err(|error| error.to_string())?;
            let status = client.status_v2().map_err(|error| error.to_string())?;
            Ok(status.codingplan_free.map(plan_from))
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// What the account has spent, from the same service the windows come from.
    ///
    /// Shaped into the neutral type here, where the service's own vocabulary
    /// still is: the per-model maps become a list biggest-first, and the daily
    /// rows keep their order. A screen drawing a chart should not have to know
    /// that the service answers in hash maps.
    async fn fetch_usage(&self) -> Result<Option<AccountUsage>, String> {
        tokio::task::spawn_blocking(move || -> Result<Option<AccountUsage>, String> {
            let client = atomcode_codingplan::client::Client::from_stored_auth(
                atomcode_coding::config::product_dirs_from_env().user(),
            )
            .map_err(|error| error.to_string())?;
            let usage = client.usage().map_err(|error| error.to_string())?;
            Ok(Some(usage_from(usage)))
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

/// What the account has spent, in the runtime's own words.
///
/// A named function rather than a closure inside the fetch, for the reason
/// [`window_from`] is one: what a mapping carries has to be judgeable without a
/// network, and a field-by-field map is the shape that loses a field without
/// anything going red. This one has lost one already — `model_tokens` on each
/// row, which is the whole per-model breakdown a chart draws its lines from.
fn usage_from(usage: atomcode_codingplan::usage::UsageResponse) -> AccountUsage {
    let mut models: Vec<ModelUse> = usage
        .model_tokens
        .iter()
        .map(|(name, tokens)| ModelUse {
            name: name.clone(),
            tokens: *tokens,
            requests: usage.model_counts.get(name).copied().unwrap_or(0),
        })
        .collect();
    models.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
    // The service breaks every day down by model, and a chart wants it that way
    // round: one line per model across every day. Taken in the order `models`
    // is already in, so the nth series and the nth row of the table are the
    // same model — which is what lets a colour stand in for a name.
    let series: Vec<ModelSeries> = models
        .iter()
        .map(|model| ModelSeries {
            name: model.name.clone(),
            daily: usage
                .rows
                .iter()
                .map(|row| row.model_tokens.get(&model.name).copied().unwrap_or(0))
                .collect(),
        })
        .collect();
    AccountUsage {
        from: usage.start_date,
        to: usage.end_date,
        models,
        daily: usage
            .rows
            .into_iter()
            .map(|row| DayUse {
                date: row.date,
                tokens: row.total_tokens,
                requests: row.total_counts,
            })
            .collect(),
        series,
        total_tokens: usage.total_tokens,
        total_requests: usage.total_counts,
    }
}

/// The account's plan, in the runtime's own words.
///
/// `status == 1` is the service's way of saying the plan is live; everything
/// else is not, and an expired plan is still reported rather than dropped — a
/// person whose plan lapsed needs to be told that, and dropping it here would
/// show them a page with nothing where their subscription used to be.
fn plan_from(plan: atomcode_codingplan::types::PlanInfo) -> Entitlement {
    Entitlement {
        plan: plan.plan_name,
        active: plan.status == 1,
        claimed_at: plan.claimed_at,
        expires_at: plan.expires_at,
        remaining_days: plan.remaining_days,
        total_days: plan.total_days,
    }
}

/// One account-service window, in the runtime's own words.
///
/// A named function rather than a closure in the fetch, so what it carries can
/// be judged without a network: this mapping quietly dropped `calls_used` and
/// `usage_percent` until 2026-09-20, and the cost was a screen that could say
/// when a window resets and never how much of it was gone. A field-by-field
/// map is exactly the shape that loses a field without anything going red.
fn window_from(window: atomcode_codingplan::types::RateLimitWindow) -> RateLimitWindow {
    RateLimitWindow {
        window_size_seconds: window.window_size_seconds,
        quota_exhausted: window.quota_exhausted,
        reset_at_display: window.reset_at_display,
        seconds_until_reset: window.seconds_until_reset,
        reset_label: window.reset_label,
        call_limit: window.call_limit,
        calls_used: window.calls_used,
        usage_percent: window.usage_percent,
    }
}

pub fn coding_plan_rate_limit_source() -> Arc<dyn RateLimitWindowSource> {
    Arc::new(CodingPlanRateLimitSource)
}

pub fn coding_provider_factory() -> Arc<dyn atomcode_coding::CodingProviderFactory> {
    atomcode_coding::atomgit_provider_factory(atomcode_auth::ATOMCODE_USER_AGENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plan crosses whole, and `status` becomes a yes-or-no rather than a
    /// number nobody above this line could interpret.
    ///
    /// The third field-by-field map in this file, and the third one written
    /// with a criterion beside it — the first two each lost a field silently.
    /// The expired case is asserted because dropping it is the tempting bug:
    /// it looks like "nothing to show" and reads like "you never had a plan".
    #[test]
    fn a_plan_crosses_with_its_dates_and_whether_it_still_runs() {
        let upstream = |status| atomcode_codingplan::types::PlanInfo {
            plan_name: "CodingPlan Pro".into(),
            status,
            claimed_at: "2026-07-30".into(),
            expires_at: "2036-07-30".into(),
            remaining_days: 3601,
            total_days: 3653,
            apply_id: 7,
        };
        let live = plan_from(upstream(1));
        assert_eq!(live.plan, "CodingPlan Pro");
        assert!(live.active, "status 1 is the service's yes");
        assert_eq!(live.claimed_at, "2026-07-30");
        assert_eq!(live.expires_at, "2036-07-30");
        assert_eq!(live.remaining_days, 3601);
        assert_eq!(live.total_days, 3653);
        assert!(
            !plan_from(upstream(0)).active,
            "and anything else is a no — still crossed, not dropped"
        );
    }

    /// The per-model breakdown of each day reaches the runtime too.
    ///
    /// The same mapping as the windows, and the same failure: `UsageRow` says
    /// what every model spent on that day, and the first version of this map
    /// kept only the row's total — so a chart could draw one line and never
    /// say whose. Asserted on the shape a chart reads it in: one series per
    /// model, in the table's own order, each as long as the days.
    #[test]
    fn every_model_keeps_its_own_day_by_day_figures() {
        let day = |date: &str, small: u64, big: u64| atomcode_codingplan::usage::UsageRow {
            date: date.into(),
            model_counts: [("small".to_string(), 1), ("big".to_string(), 2)]
                .into_iter()
                .collect(),
            model_tokens: [("small".to_string(), small), ("big".to_string(), big)]
                .into_iter()
                .collect(),
            total_counts: 3,
            total_tokens: small + big,
        };
        let upstream = atomcode_codingplan::usage::UsageResponse {
            days: 2,
            start_date: "2026-09-19".into(),
            end_date: "2026-09-20".into(),
            models: vec!["big".into(), "small".into()],
            rows: vec![day("2026-09-19", 1, 10), day("2026-09-20", 2, 20)],
            model_tokens: [("small".to_string(), 3), ("big".to_string(), 30)]
                .into_iter()
                .collect(),
            model_counts: [("small".to_string(), 2), ("big".to_string(), 4)]
                .into_iter()
                .collect(),
            total_tokens: 33,
            total_counts: 6,
        };
        let crossed = usage_from(upstream);
        // Biggest first, and the series in the same order — a colour can only
        // stand in for a name while the nth line and the nth row agree.
        assert_eq!(
            crossed
                .models
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>(),
            ["big", "small"]
        );
        assert_eq!(
            crossed
                .series
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["big", "small"]
        );
        assert_eq!(crossed.series[0].daily, vec![10, 20], "big, day by day");
        assert_eq!(crossed.series[1].daily, vec![1, 2], "small, day by day");
        assert_eq!(
            crossed.daily.iter().map(|d| d.tokens).collect::<Vec<_>>(),
            [11, 22]
        );
        assert_eq!(crossed.total_tokens, 33);
        assert_eq!(crossed.total_requests, 6);
    }

    /// Everything the account service says about a window reaches the runtime.
    ///
    /// Written because this mapping lost two fields and nothing noticed: the
    /// screen drew a reset time and no usage, and every test stayed green
    /// because no test looked at the mapping. Asserted field by field, which is
    /// the only shape that catches the next one going missing.
    #[test]
    fn a_window_crosses_with_everything_the_service_said_about_it() {
        let upstream = atomcode_codingplan::types::RateLimitWindow {
            window_size_seconds: 18_000,
            quota_exhausted: true,
            reset_at_display: "14:30".into(),
            seconds_until_reset: 3600,
            reset_label: "5 小时".into(),
            call_limit: 1000,
            calls_used: 420,
            usage_percent: 42.0,
            rule_index: 0,
            show_enable: 1,
            window_hours: 5,
            reset_at: "2026-09-20T14:30:00Z".into(),
            usage_status_desc: "42% used".into(),
        };
        let crossed = window_from(upstream);
        assert_eq!(crossed.window_size_seconds, 18_000);
        assert!(crossed.quota_exhausted);
        assert_eq!(crossed.reset_at_display, "14:30");
        assert_eq!(crossed.seconds_until_reset, 3600);
        assert_eq!(crossed.reset_label, "5 小时");
        assert_eq!(crossed.call_limit, 1000);
        // The two that were being dropped.
        assert_eq!(crossed.calls_used, 420);
        assert_eq!(crossed.usage_percent, 42.0);
    }
}
