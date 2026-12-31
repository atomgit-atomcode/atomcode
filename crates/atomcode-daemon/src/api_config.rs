use atomcode_config::config::provider::ProviderConfig;
use atomcode_config::config::Config;
use atomcode_config::i18n::{t, Msg};
use atomcode_config::ConfigStore;
use axum::{response::IntoResponse, Json};

use crate::{json_error, ConfigResponse, ProviderAccountInfo, ProviderInfo, ProviderPresetInfo};

use atomcode_config::vision_preprocessor::{
    select_vision_preprocessor, vision_preprocessor_status,
};

#[derive(serde::Deserialize)]
pub(crate) struct VisionPreprocessorUpdate {
    provider: String,
}

pub(crate) async fn set_vision_preprocessor(
    Json(request): Json<VisionPreprocessorUpdate>,
) -> axum::response::Response {
    // Validate against the latest snapshot inside the same locked update as
    // persistence. Other model/account edits must not be overwritten.
    match update_config(|config| select_vision_preprocessor(config, &request.provider)) {
        Ok(config) => Json(config_response(&config)).into_response(),
        Err(error) => json_error(axum::http::StatusCode::BAD_REQUEST, error).into_response(),
    }
}

/// Load config from disk.
pub(crate) fn load_config() -> Result<Config, String> {
    load_config_with_warnings().map(|(config, _)| config)
}

/// [`load_config`], with a line for each setting in the file that did not take
/// effect: what the terminal says when it starts.
pub(crate) fn load_config_with_warnings() -> Result<(Config, Vec<String>), String> {
    let path = Config::default_path();
    match Config::load_with_diagnostics(&path) {
        Ok(loaded) => Ok(loaded),
        Err(e) => {
            let is_missing = e.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
            });
            if is_missing {
                Ok((empty_config(), Vec::new()))
            } else {
                Err(t(Msg::WebFailedLoadConfig {
                    error: &format!("{:#}", e),
                })
                .into_owned())
            }
        }
    }
}

fn empty_config() -> Config {
    Config::default()
}

/// Build a sanitized ConfigResponse from a loaded Config.
///
/// Lists the unified model catalog (`logical_models`) so new-schema and folded
/// CodingPlan models — which no longer live in `config.providers` — are still
/// selectable in the webui. Each selection id is reconstructed into a
/// `ProviderConfig` view via the resolution boundary.
pub(crate) fn config_response(config: &Config) -> ConfigResponse {
    let default_selection = config.effective_model_selection().unwrap_or_default();
    let logical_models = config.logical_models();
    let mut ids: Vec<String> = logical_models.keys().cloned().collect();
    ids.sort();
    let providers = ids
        .iter()
        .filter_map(|id| {
            config.provider_config_for_selection(id).map(|p| {
                let mut info =
                    provider_info(id, &p, config.model_vision_override(id), &default_selection);
                let logical = logical_models.get(id);
                info.account = logical.map(|m| m.account.clone());
                info.display_name = config
                    .models
                    .get(id)
                    .and_then(|m| m.display_name.clone())
                    .filter(|name| !name.trim().is_empty());
                info.managed = config.selection_is_codingplan_managed(id) || info.requires_login;
                info
            })
        })
        .collect();
    ConfigResponse {
        path: Config::default_path(),
        default_provider: default_selection,
        default_workdir: config.default_workdir.clone(),
        vision_preprocessor_provider: config.vision_preprocessor_provider.clone(),
        vision_preprocessor_status: vision_preprocessor_status(config),
        providers,
        provider_accounts: {
            let mut accounts: Vec<_> = config
                .logical_accounts()
                .into_iter()
                .map(|(id, account)| {
                    let preset = atomcode_config::config::provider_preset::preset_or_compatible(
                        &account.provider,
                    );
                    let mut model_ids: Vec<_> = logical_models
                        .iter()
                        .filter(|(_, model)| model.account == id)
                        .map(|(selection, _)| selection.clone())
                        .collect();
                    model_ids.sort();
                    let resolved: Vec<_> = model_ids
                        .iter()
                        .filter_map(|selection| config.resolve_model(Some(selection)).ok())
                        .collect();
                    let base_url = account
                        .base_url
                        .clone()
                        .or_else(|| preset.default_base_url.map(str::to_string));
                    let has_saved_api_key = account
                        .api_key
                        .as_deref()
                        .is_some_and(|key| !key.trim().is_empty());
                    let managed = config.account_is_codingplan_managed(&id)
                        || base_url
                            .as_deref()
                            .is_some_and(atomcode_auth::gateway_crypto::is_atomgit_gateway);
                    let wire = preset.provider_type.wire();
                    ProviderAccountInfo {
                        label: atomcode_config::provider_book::account_label(config, &id),
                        preset_name: preset.display_name.to_string(),
                        custom: is_generic_protocol(preset.id),
                        discoverable: supports_model_listing(wire, base_url.as_deref()),
                        probeable: wire == "openai",
                        id: id.clone(),
                        header_names: account.headers.names(),
                        provider: account.provider,
                        display_name: account.display_name,
                        provider_type: preset.provider_type.wire().to_string(),
                        base_url,
                        has_api_key: has_saved_api_key
                            || resolved.iter().any(|model| model.api_key.is_some()),
                        managed,
                        model_ids,
                        legacy: config.providers.contains_key(&id),
                    }
                })
                .collect();
            accounts.sort_by(|a, b| a.id.cmp(&b.id));
            accounts
        },
        provider_presets: atomcode_config::config::provider_preset::PRESETS
            .iter()
            // AtomGit/CodingPlan is provisioned by `/login`; presenting it as a
            // manually configurable API-key provider would create a broken,
            // user-owned lookalike. Existing CodingPlan models are still listed
            // above through the unified model catalog.
            .filter(|preset| {
                !matches!(
                    preset.id,
                    "atomgit" | "openai-compatible" | "anthropic-compatible"
                )
            })
            .map(preset_info)
            .collect(),
        reasoning_effort_levels: atomcode_config::config::REASONING_EFFORT_LEVELS
            .iter()
            .map(|level| level.to_string())
            .collect(),
        provider_protocols: GENERIC_PROTOCOLS
            .iter()
            .filter_map(|id| atomcode_config::config::provider_preset::preset(id))
            .map(preset_info)
            .collect(),
        notifications: crate::NotificationConfigInfo {
            enabled: config.notifications.enabled,
            min_duration_secs: config.notifications.min_duration_secs,
            bell: config.notifications.bell,
        },
    }
}

/// Build a sanitized ProviderInfo from a name + ProviderConfig.
/// The protocols a person points at their own endpoint, in the order a form
/// offers them.
const GENERIC_PROTOCOLS: [&str; 4] = [
    "openai-compatible",
    "anthropic-compatible",
    "openai-responses",
    "ollama",
];

fn is_generic_protocol(id: &str) -> bool {
    GENERIC_PROTOCOLS.contains(&id)
}

fn supports_model_listing(wire: &str, base_url: Option<&str>) -> bool {
    use atomcode_capabilities::provider::discovery::{catalog, discovery_protocol};
    discovery_protocol(wire).is_some()
        || base_url.is_some_and(|url| catalog::supports_lookup(url, wire))
}

fn preset_info(
    preset: &atomcode_config::config::provider_preset::ProviderPreset,
) -> ProviderPresetInfo {
    use atomcode_config::config::provider_preset::{AuthKind, ModelSource};
    ProviderPresetInfo {
        id: preset.id.to_string(),
        display_name: preset.display_name.to_string(),
        provider_type: preset.provider_type.wire().to_string(),
        default_base_url: preset.default_base_url.map(str::to_string),
        requires_api_key: !matches!(preset.auth_kind, AuthKind::None),
        model_source: match preset.model_source {
            ModelSource::Embedded => "embedded",
            ModelSource::DiscoveryApi => "discovery_api",
            ModelSource::Manual => "manual",
        }
        .to_string(),
        discoverable: supports_model_listing(preset.provider_type.wire(), preset.default_base_url),
        connections: atomcode_config::config::provider_preset::connections(preset.id)
            .iter()
            .map(|choice| crate::ProviderConnectionInfo {
                provider_type: choice.provider_type.wire().to_string(),
                base_urls: choice
                    .base_urls
                    .iter()
                    .map(|url| (*url).to_string())
                    .collect(),
            })
            .collect(),
    }
}

pub(crate) fn provider_info(
    name: &str,
    p: &ProviderConfig,
    supports_vision_override: Option<bool>,
    default_provider: &str,
) -> ProviderInfo {
    ProviderInfo {
        name: name.to_string(),
        provider_type: p.provider_type.clone(),
        model: p.model.clone(),
        supports_vision: p.accepts_images(),
        supports_vision_override,
        base_url: p.base_url.clone(),
        has_api_key: p.resolved_api_key().is_some(),
        requires_login: p
            .base_url
            .as_deref()
            .is_some_and(atomcode_auth::gateway_crypto::is_atomgit_gateway),
        is_default: name == default_provider,
        context_window: p.context_window,
        max_tokens: p.max_tokens,
        thinking_enabled: p.thinking_enabled,
        thinking_budget: p.thinking_budget,
        thinking_type: p.thinking_type.clone(),
        thinking_keep: p.thinking_keep.clone(),
        reasoning_history: p.reasoning_history.clone(),
        reasoning_effort: p.reasoning_effort.clone(),
        skip_tls_verify: p.skip_tls_verify,
        ephemeral: p.ephemeral,
        account: None,
        display_name: None,
        reasoning_effort_levels: p.reasoning_effort_levels.clone(),
        managed: false,
    }
}

/// Validate a provider name. Returns the trimmed name on success.
pub(crate) fn validate_provider_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(t(Msg::WebProviderNameCannotEmpty).into());
    }
    if trimmed == "." || trimmed == ".." {
        return Err(t(Msg::WebProviderNameCannot).into());
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains('\t')
    {
        return Err(t(Msg::WebProviderNameContainNulNewlineCarriage).into());
    }
    Ok(trimmed.to_string())
}

/// Apply one config delta to the latest on-disk snapshot. Provider/config API
/// handlers should use this instead of load-mutate-save to avoid lost updates
/// when an IDE and TUI write concurrently.
pub(crate) fn update_config(
    mutate: impl FnOnce(&mut Config) -> anyhow::Result<()>,
) -> Result<Config, String> {
    ConfigStore::default_store()
        .update(mutate)
        .map(|commit| commit.snapshot.config)
        .map_err(|e| {
            t(Msg::WebFailedUpdateConfig {
                error: &format!("{:#}", e),
            })
            .into_owned()
        })
}

// ============================================================================
// Handlers
// ============================================================================

/// The config as just read from the file, and what in it did not take effect.
#[derive(serde::Serialize)]
struct ConfigReadResponse {
    #[serde(flatten)]
    config: ConfigResponse,
    config_warnings: Vec<String>,
}

/// GET /config - Returns sanitized config state.
pub(crate) async fn get_config() -> impl IntoResponse {
    let (config, config_warnings) = match load_config_with_warnings() {
        Ok(loaded) => loaded,
        Err(e) => {
            return json_error(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e).into_response()
        }
    };
    Json(ConfigReadResponse {
        config: config_response(&config),
        config_warnings,
    })
    .into_response()
}

#[derive(serde::Serialize)]
struct ConfigReloadResponse {
    #[serde(flatten)]
    config: ConfigReadResponse,
    live_provider_sync: crate::live_api::LiveProviderSync,
}

/// POST /config/reload - Refresh config and reconcile the existing live provider.
pub(crate) async fn reload_config(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
) -> impl IntoResponse {
    let (config, config_warnings) = match load_config_with_warnings() {
        Ok(loaded) => loaded,
        Err(e) => {
            return json_error(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e).into_response()
        }
    };
    let live = crate::live_api::sync_live_provider_config(&config, state.telemetry.clone()).await;
    // The CUE provider cache is keyed by a fingerprint of the credentials and
    // endpoint, so it would rebuild on its own — but the reload is the moment
    // the user says "my settings changed", so dropping it here makes the next
    // request pick the new model immediately.
    state.cue_providers.clear();
    Json(ConfigReloadResponse {
        config: ConfigReadResponse {
            config: config_response(&config),
            config_warnings,
        },
        live_provider_sync: live,
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_response_preserves_stale_vl_selection_and_reports_capability() {
        use atomcode_config::vision_preprocessor::VisionPreprocessorStatus;
        let mut config = Config::default();
        config.vision_preprocessor_provider = Some("removed-vl".into());
        let response = config_response(&config);
        assert_eq!(
            response.vision_preprocessor_provider.as_deref(),
            Some("removed-vl")
        );
        assert_eq!(
            response.vision_preprocessor_status,
            VisionPreprocessorStatus::Unresolvable
        );
        let mut vl = provider("https://example.invalid");
        vl.supports_vision = Some(true);
        config.providers.insert("vl".into(), vl);
        select_vision_preprocessor(&mut config, "vl").unwrap();
        assert_eq!(
            config_response(&config).vision_preprocessor_status,
            VisionPreprocessorStatus::Resolved
        );
        config.providers.get_mut("vl").unwrap().supports_vision = Some(false);
        assert_eq!(
            config_response(&config).vision_preprocessor_status,
            VisionPreprocessorStatus::Unsupported
        );
        select_vision_preprocessor(&mut config, "").unwrap();
        assert_eq!(
            config_response(&config).vision_preprocessor_status,
            VisionPreprocessorStatus::Unconfigured
        );
    }

    fn provider(base_url: &str) -> ProviderConfig {
        ProviderConfig {
            api_key_is_resolved: false,
            headers: Default::default(),
            provider_type: "openai".into(),
            api_key: None,
            model: "model".into(),
            base_url: Some(base_url.into()),
            system_prompt: None,
            supports_vision: None,
            user_agent: None,
            context_window: 128_000,
            max_tokens: None,
            thinking_type: None,
            thinking_keep: None,
            reasoning_history: None,
            reasoning_effort: None,
            reasoning_effort_levels: None,
            alias: None,
            desc: None,
            alias_en: None,
            desc_en: None,
            thinking_enabled: None,
            thinking_budget: None,
            skip_tls_verify: false,
            ephemeral: false,
            capable_model: None,
            retry_max_attempts: None,
            response_header_timeout_secs: None,
        }
    }

    #[test]
    fn config_response_lists_new_schema_and_folded_codingplan_models() {
        // A config where the selectable models live ONLY in the new schema
        // (provider_accounts + models) — none in [providers.*].
        let config: Config = serde_json::from_value(serde_json::json!({
            "default_model": "AtomGit-GLM-5.2",
            "provider_accounts": { "AtomGit": { "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1" } },
            "models": {
                "AtomGit-GLM-5.2": { "account": "AtomGit", "model": "GLM-5.2", "context_window": 128000 },
                "AtomGit-Qwen": { "account": "AtomGit", "model": "Qwen", "context_window": 128000 }
            }
        }))
        .unwrap();
        let resp = config_response(&config);
        let names: Vec<&str> = resp.providers.iter().map(|p| p.name.as_str()).collect();
        assert!(
            names.contains(&"AtomGit-GLM-5.2"),
            "new-schema model listed"
        );
        assert!(names.contains(&"AtomGit-Qwen"));
        assert_eq!(resp.default_provider, "AtomGit-GLM-5.2");
        let glm = resp
            .providers
            .iter()
            .find(|p| p.name == "AtomGit-GLM-5.2")
            .unwrap();
        assert!(glm.is_default);
        assert!(glm.requires_login, "gateway base_url ⇒ requires login");
        assert_eq!(glm.model, "GLM-5.2");
        assert!(resp
            .provider_presets
            .iter()
            .any(|preset| preset.id == "deepseek"));
        assert!(!resp
            .provider_presets
            .iter()
            .any(|preset| preset.id == "atomgit"));
        let atomgit = resp
            .provider_accounts
            .iter()
            .find(|account| account.id == "AtomGit")
            .unwrap();
        assert_eq!(atomgit.model_ids.len(), 2);
        assert!(atomgit.managed);
    }

    #[test]
    fn config_response_exposes_only_credential_presence_for_accounts() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "provider_accounts": {
                "taotoken": {
                    "provider": "openai",
                    "base_url": "https://taotoken.net/api/v1",
                    "api_key": "must-not-leave-daemon",
                    "headers": { "X-Custom-Auth": "header-must-not-leave-daemon" }
                }
            },
            "models": {
                "taotoken/model-a": { "account": "taotoken", "model": "model-a" }
            }
        }))
        .unwrap();

        let response = config_response(&config);
        let account = response
            .provider_accounts
            .iter()
            .find(|account| account.id == "taotoken")
            .unwrap();
        assert!(account.has_api_key);
        assert_eq!(account.header_names, ["x-custom-auth"]);
        assert_eq!(account.model_ids, ["taotoken/model-a"]);
        let json = serde_json::to_string(&response).unwrap();
        assert!(!json.contains("must-not-leave-daemon"));
    }

    #[test]
    fn config_response_reports_saved_credential_before_first_model_is_added() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "provider_accounts": {
                "taotoken": {
                    "provider": "openai",
                    "base_url": "https://taotoken.net/api/v1",
                    "api_key": "account-only-secret"
                },
                "AtomGit": {
                    "provider": "openai",
                    "base_url": "https://llm-api.atomgit.com/v1"
                }
            }
        }))
        .unwrap();

        let response = config_response(&config);
        let taotoken = response
            .provider_accounts
            .iter()
            .find(|account| account.id == "taotoken")
            .unwrap();
        assert!(taotoken.has_api_key);
        assert!(taotoken.model_ids.is_empty());
        let atomgit = response
            .provider_accounts
            .iter()
            .find(|account| account.id == "AtomGit")
            .unwrap();
        assert!(atomgit.managed);
        assert!(atomgit.model_ids.is_empty());
        let json = serde_json::to_string(&response).unwrap();
        assert!(!json.contains("account-only-secret"));
    }

    #[test]
    fn provider_info_reports_login_dependency_from_gateway() {
        assert!(
            provider_info(
                "renamed",
                &provider("https://llm-api.atomgit.com/v1"),
                None,
                "renamed"
            )
            .requires_login
        );
        assert!(
            !provider_info(
                "AtomGit-looking-custom",
                &provider("https://example.test/v1"),
                None,
                "AtomGit-looking-custom"
            )
            .requires_login
        );
    }

    #[test]
    fn config_response_preserves_auto_override_separately_from_effective_capability() {
        let mut config = Config::with_default_provider("custom");
        let mut auto = provider("https://example.test/v1");
        auto.model = "qwen3-vl-plus".into();
        auto.supports_vision = None;
        config.providers.insert("custom".into(), auto);

        let response = config_response(&config);
        let info = response
            .providers
            .iter()
            .find(|provider| provider.name == "custom")
            .unwrap();
        assert!(info.supports_vision, "Auto resolves to the model heuristic");
        assert_eq!(info.supports_vision_override, None, "Auto remains visible");
    }
}

/// Only selection IDs and effort levels are returned; account credentials stay private.
pub(crate) async fn get_mode_models() -> axum::response::Response {
    match load_config() {
        Ok(config) => Json(serde_json::json!({"bindings": {"plan":config.modes.plan,"build":config.modes.build},
            "models": atomcode_config::mode_models::model_choices(&config), "reasoning_effort_levels": atomcode_config::config::REASONING_EFFORT_LEVELS})).into_response(),
        Err(error) => json_error(axum::http::StatusCode::INTERNAL_SERVER_ERROR, error).into_response(),
    }
}
pub(crate) async fn set_mode_models(
    Json(bindings): Json<atomcode_config::mode_models::ModeModels>,
) -> axum::response::Response {
    let result = ConfigStore::new(Config::default_path()).update_document(|document| {
        atomcode_config::mode_models::patch_bindings(document, &bindings)
    });
    match result {
        Ok(_) => match crate::native_live::update_mode_bindings(bindings).await {
            Ok(()) | Err(crate::live_hub::HubError::Unbound) => get_mode_models().await,
            Err(error) => json_error(
                axum::http::StatusCode::CONFLICT,
                t(Msg::WebModePreferencesSavedLiveApplicationFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            )
            .into_response(),
        },
        Err(error) => {
            json_error(axum::http::StatusCode::BAD_REQUEST, format!("{error:#}")).into_response()
        }
    }
}
