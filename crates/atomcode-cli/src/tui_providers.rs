//! The providers port for `atomcode --tui`, filled by the launcher.
//!
//! The other half of `atomcode_tui::providers`: the screen draws the accounts
//! and models and works them; this knows which file they live in, what the
//! schema calls them, and what has to happen to the running graph when one
//! changes (`docs/adr/0022` §3).
//!
//! Three facts decide the shape:
//!
//! - **What a person sees is the *logical* configuration.** `logical_accounts`
//!   and `logical_models` are the one answer that folds the new
//!   `[provider_accounts]` / `[models]` schema together with the legacy flat
//!   `[providers.*]` table and the CodingPlan group. The previous `/provider`
//!   read `config.providers` directly and was therefore blind to every account
//!   in the new schema — this is the bug this module exists to end.
//! - **A write is a document patch.** `atomcode_config::provider_edit` touches
//!   the keys the panel owns and leaves a person's comments, ordering and
//!   hand-written keys alone, the way the settings port does.
//! - **A credential goes in and never comes out.** `api_key` is written when the
//!   person types one and is never read back into a row: what crosses the seam
//!   is [`AccountRow::has_key`], a bool. The same rule `ProviderChoice::about`
//!   and `HostConfig::identity` follow, for the same reason — these answers are
//!   drawn on a screen and kept in a log (`docs/adr/0021`).

use atomcode_config::i18n::{t as pt, Msg as PMsg};
use atomcode_i18n::screen::{t as tr, Msg as SMsg};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use atomcode_capabilities::provider::probe::{probe_chat_endpoint, ProbeTarget};
use atomcode_config::config::provider::model_list_order;
use atomcode_config::config::{provider_preset, Config};
use atomcode_config::provider_book::{
    AccountEdit, AccountInput, BookError, ModelEdit, ModelInput, ProviderBook,
};
use atomcode_config::provider_edit::Edit;
use atomcode_plexus::{Context, Plugin};
use atomcode_tui::module::{Modules, Mounted};
use atomcode_tui::plugin::ModulesSvc;
use atomcode_tui::providers::{
    AccountDraft, AccountRow, ModelDraft, ModelRow, ProbeFuture, Protocol, Providers, ProvidersView,
};
use serde_json::Value;

/// The row's name, one string shared by the plugin and the layer that names it.
pub const ROW: &str = "tui-panel-providers";

/// The row that puts the providers panel on screen.
///
/// **The launcher's row, not the screen's**, the same as `tui-panel-settings`
/// and for the same reason: `atomcode-tui` ships the panel's *view* and knows
/// nothing about a configuration file. The row exists because *this* product has
/// providers to manage.
pub struct ProvidersRow;

#[async_trait]
impl Plugin for ProvidersRow {
    fn name(&self) -> &'static str {
        ROW
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tui-modules"]
    }
    fn description(&self) -> &'static str {
        "the provider panel: accounts and models as this launcher reads them, and an edit going back over the seam"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let mods = ctx.require::<ModulesSvc>().map_err(|e| e.to_string())?;
        let view = Arc::new(Mounted::<atomcode_tui::modules::providers::Providers>::new());
        let id = <atomcode_tui::modules::providers::Providers as atomcode_tui::module::View>::id();
        mods.add_view(view)?;
        let m: Arc<Modules> = mods.clone();
        let _ = ctx.effect(move || m.remove_view(id));
        Ok(())
    }
}

/// The layer that puts the row on screen.
///
/// `[[insert]]` rather than a patch: the screen's own tree does not name this
/// row at all, because a screen with no providers port has no providers to
/// manage. So the launcher inserts the row it owns, and the two travel together.
pub fn row_layer() -> String {
    format!("[[insert]]\nname = \"{ROW}\"\n")
}

/// The protocols the add/edit form cycles through, in display order.
///
/// The generic endpoints, local Ollama, Responses and DeepSeek Messages.
/// Other vendor presets are offered on the account list — a person
/// adding "deepseek" reaches it as an offer on the account list, and putting
/// forty vendors in a left-right toggle would make the toggle useless.
const PROTOCOLS: [&str; 5] = [
    "openai-compatible",
    "anthropic-compatible",
    "ollama",
    "openai-responses",
    "deepseek-messages",
];

/// Where the providers live, and how to write them.
///
/// Holds the path rather than a loaded `Config`, for the reason
/// [`crate::tui_settings::ConfigSettings`] does: a value read once at start-up
/// goes stale the moment anything else writes the file, and the point of the
/// panel is that it shows what is *there*.
pub struct ConfigProviders {
    pub path: PathBuf,
}

impl ConfigProviders {
    pub fn new(path: PathBuf) -> Arc<Self> {
        Arc::new(Self { path })
    }

    /// Every write goes through the book the web page uses too, so the two
    /// screens cannot come to disagree about what a gesture does to the file.
    fn book(&self) -> ProviderBook {
        ProviderBook::new(self.path.clone())
    }

    fn load(&self) -> Config {
        self.book().load()
    }

    fn read(&self) -> ProvidersView {
        let config = self.load();
        ProvidersView::new(
            accounts(&config),
            models(&config),
            protocols(),
            atomcode_config::config::REASONING_EFFORT_LEVELS
                .iter()
                .map(|level| level.to_string())
                .collect(),
        )
        .with_connections(
            provider_preset::PRESETS
                .iter()
                .filter_map(|preset| {
                    let choices = provider_preset::connections(preset.id);
                    (!choices.is_empty()).then(|| {
                        (
                            preset.id.to_string(),
                            choices
                                .iter()
                                .map(|choice| atomcode_tui::providers::PresetConnection {
                                    protocol: Protocol {
                                        id: choice.preset_id.to_string(),
                                        label: protocol_label(choice.provider_type),
                                        endpoint: choice
                                            .base_urls
                                            .first()
                                            .map(|url| (*url).to_string()),
                                        needs_key: true,
                                    },
                                    base_urls: choice
                                        .base_urls
                                        .iter()
                                        .map(|url| (*url).to_string())
                                        .collect(),
                                })
                                .collect(),
                        )
                    })
                })
                .collect(),
        )
    }
}

/// The account list: what is configured, then what could be.
///
/// Configured accounts first, by how many models they carry — an account a
/// person actually uses is the one they are looking for — then every preset
/// vendor that is not set up yet, as an offer. Pure-legacy `[providers.*]`
/// entries are **not** listed here: they are one row on the model list, which is
/// where a flat entry is one selectable thing rather than an account with models
/// under it.
fn accounts(config: &Config) -> Vec<AccountRow> {
    let logical = config.logical_accounts();
    let models = config.logical_models();
    let mut configured: Vec<(String, usize)> = logical
        .keys()
        .filter(|id| {
            config.provider_accounts.contains_key(*id)
                || atomcode_config::config::is_codingplan_provider_name(id)
        })
        .map(|id| {
            let count = models.values().filter(|m| &m.account == id).count();
            (id.clone(), count)
        })
        .collect();
    configured.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut out: Vec<AccountRow> = configured
        .into_iter()
        .map(|(id, count)| {
            let account = logical.get(&id);
            let preset = account
                .map(|a| provider_preset::preset_or_compatible(&a.provider))
                .unwrap_or(&provider_preset::OPENAI_COMPATIBLE);
            let managed = config.account_is_codingplan_managed(&id);
            AccountRow {
                label: label_for(config, &id),
                protocol: protocol_label(preset.provider_type),
                endpoint: account
                    .and_then(|a| a.base_url.clone())
                    .or_else(|| preset.default_base_url.map(str::to_string))
                    .unwrap_or_default(),
                models: count,
                // A gateway account signs with an OAuth token rather than a key
                // in the file, and a row saying "no credential" about an account
                // that works would be a row telling a person to fix nothing.
                has_key: managed || account.is_some_and(has_stored_key),
                managed,
                configured: true,
                id,
            }
        })
        .collect();

    // The offers. A vendor is only worth offering when it has an endpoint to
    // dispatch against that is not the gateway: the `*-compatible` presets have
    // none (they are reached through "add", where a person types one), and the
    // gateway's own account is signed in through `/login`, not typed in here.
    for preset in provider_preset::PRESETS {
        let dispatchable = preset
            .default_base_url
            .is_some_and(|url| !atomcode_auth::gateway_crypto::is_atomgit_gateway(url));
        if !dispatchable
            || PROTOCOLS.contains(&preset.id)
            || atomcode_config::config::is_codingplan_provider_name(preset.id)
            || out.iter().any(|row| row.id == preset.id)
        {
            continue;
        }
        out.push(AccountRow {
            id: preset.id.to_string(),
            label: preset.display_name.to_string(),
            protocol: protocol_label(preset.provider_type),
            endpoint: preset.default_base_url.unwrap_or_default().to_string(),
            models: 0,
            has_key: false,
            managed: false,
            configured: false,
        });
    }
    out
}

/// The model list, grouped by account — the same order `/model` lists them in.
fn models(config: &Config) -> Vec<ModelRow> {
    let logical = config.logical_models();
    let mut ids: Vec<&String> = logical.keys().collect();
    ids.sort_by_key(|id| {
        logical
            .get(*id)
            .map(model_list_order)
            .unwrap_or_else(|| ((*id).clone(), u32::MAX, String::new()))
    });
    let default = config.effective_model_selection();
    ids.into_iter()
        .filter_map(|id| {
            let model = logical.get(id)?;
            Some(ModelRow {
                id: id.clone(),
                account: model.account.clone(),
                model: model.model.clone(),
                window: model.context_window,
                max_tokens: model.max_tokens,
                vision: model.supports_vision,
                effort: model.reasoning_effort.clone(),
                levels: model.reasoning_effort_levels.clone().unwrap_or_default(),
                // What the *file* would start on. The screen overwrites this
                // with the session's own model, which is the one a person means
                // by "the one I am on" — see `ProvidersView::with_current`.
                current: default.as_deref() == Some(id.as_str()),
                managed: config.selection_is_codingplan_managed(id),
                alias: model.alias.clone(),
                desc: model.desc.clone(),
                alias_en: model.alias_en.clone(),
                desc_en: model.desc_en.clone(),
            })
        })
        .collect()
}

fn protocols() -> Vec<Protocol> {
    PROTOCOLS
        .iter()
        .filter_map(|id| provider_preset::preset(id))
        .map(|preset| Protocol {
            id: preset.id.to_string(),
            label: protocol_label(preset.provider_type),
            endpoint: preset.default_base_url.map(str::to_string),
            needs_key: !matches!(preset.auth_kind, provider_preset::AuthKind::None),
        })
        .collect()
}

/// The human name for a wire protocol. Exhaustive, so a new `ProviderType`
/// cannot silently be mislabelled as an old one.
fn protocol_label(ty: provider_preset::ProviderType) -> String {
    match ty {
        provider_preset::ProviderType::Anthropic => "Anthropic",
        provider_preset::ProviderType::DeepSeekMessages => "DeepSeek Messages",
        provider_preset::ProviderType::Ollama => "Ollama",
        provider_preset::ProviderType::OpenAi => "OpenAI",
        provider_preset::ProviderType::Responses => "OpenAI Responses",
    }
    .to_string()
}

/// Whether a credential is stored for this account.
///
/// A bool, and only a bool: this is the whole of what the screen is told about a
/// key, so "there is one" can be drawn without the key ever leaving the file.
fn has_stored_key(account: &atomcode_config::config::provider::ProviderAccountConfig) -> bool {
    !account.headers.is_empty()
        || !account
            .api_key
            .as_deref()
            .unwrap_or_default()
            .trim()
            .is_empty()
}

/// What to call an account on screen — the rule the web page uses too.
fn label_for(config: &Config, id: &str) -> String {
    atomcode_config::provider_book::account_label(config, id)
}

/// Why an endpoint gave no listing, in the person's words.
fn discovery_reason(error: &atomcode_capabilities::provider::discovery::DiscoveryError) -> String {
    use atomcode_capabilities::provider::discovery::{DiscoveryError, DiscoveryRequestError};
    match error {
        DiscoveryError::Unsupported => tr(SMsg::ProviderDiscoverUnsupported).into_owned(),
        DiscoveryError::BadUrl(why) => why.clone(),
        DiscoveryError::NotAListing => tr(SMsg::DiscoverNotAListing).into_owned(),
        DiscoveryError::Request(DiscoveryRequestError::OllamaUnavailable { endpoint, local }) => {
            tr(SMsg::OllamaUnavailable {
                endpoint,
                local: *local,
            })
            .into_owned()
        }
        DiscoveryError::Request(DiscoveryRequestError::Timeout) => {
            tr(SMsg::DiscoverTimedOut).into_owned()
        }
        DiscoveryError::Request(DiscoveryRequestError::ResponseTooLarge) => {
            tr(SMsg::DiscoverTooLarge).into_owned()
        }
        DiscoveryError::Request(DiscoveryRequestError::UpstreamStatus(status)) => {
            tr(SMsg::DiscoverStatus {
                status: *status,
                key: matches!(status, 401 | 403),
            })
            .into_owned()
        }
        DiscoveryError::Request(DiscoveryRequestError::Transport) => {
            tr(SMsg::DiscoverUnreachable).into_owned()
        }
    }
}

fn discovery_future(
    base_url: String,
    wire: String,
    transport: atomcode_capabilities::provider::discovery::DiscoveryTransport,
) -> atomcode_tui::providers::DiscoverFuture {
    use atomcode_capabilities::provider::discovery::discover;
    Box::pin(async move {
        discover(&base_url, &wire, &transport)
            .await
            .map(|models| {
                models
                    .into_iter()
                    .map(|model| atomcode_tui::providers::Discovered {
                        id: model.id,
                        catalog_only: model.catalog_only,
                        window: model.context_window,
                        name: model.name,
                        max_tokens: model.max_tokens,
                        vision: model.supports_vision,
                        effort: model.reasoning_effort,
                        catalog_default_effort: model.catalog_default_effort,
                        levels: model.reasoning_effort_levels,
                    })
                    .collect()
            })
            .map_err(|error| {
                let why = discovery_reason(&error);
                tr(SMsg::ProviderDiscoverFailed { why: &why }).into_owned()
            })
    })
}

impl Providers for ConfigProviders {
    fn rows(&self) -> ProvidersView {
        self.read()
    }

    fn add_account(&self, draft: &AccountDraft) -> Result<String, String> {
        self.book()
            .add_account(&AccountInput {
                headers: None,
                name: &draft.name,
                protocol: &draft.protocol,
                display_name: None,
                endpoint: &draft.endpoint,
                key: draft.key.as_deref(),
                exact_id: false,
            })
            .map_err(said)
    }

    fn edit_account(&self, id: &str, draft: &AccountDraft) -> Result<(), String> {
        self.book()
            .edit_account(
                id,
                &AccountEdit {
                    headers: None,
                    protocol: Some(&draft.protocol),
                    endpoint: Some(&draft.endpoint),
                    key: draft.key.as_deref(),
                    display_name: Edit::Keep,
                },
            )
            .map_err(said)
    }

    fn delete_account(&self, id: &str) -> Result<(), String> {
        self.book().delete_account(id).map_err(said)
    }

    fn add_model(&self, draft: &ModelDraft) -> Result<String, String> {
        self.book()
            .add_model(&ModelInput {
                account: &draft.account,
                model: &draft.model,
                id: None,
                display_name: draft.name.as_deref(),
                window: draft.window,
                max_tokens: draft.max_tokens,
                vision: draft.vision,
                effort: draft.effort.as_deref(),
                levels: draft.levels.as_deref(),
                key: draft.key.as_deref(),
                default: draft.default,
            })
            .map_err(said)
    }

    fn add_models(&self, drafts: &[ModelDraft]) -> Result<Vec<String>, String> {
        let first = drafts.first().ok_or_else(|| pt(PMsg::CliModelsSelected))?;
        if drafts.iter().any(|draft| draft.account != first.account) {
            return Err(pt(PMsg::CliModelsBelongOneAccount).into());
        }
        let inputs: Vec<_> = drafts
            .iter()
            .map(|draft| ModelInput {
                account: &draft.account,
                model: &draft.model,
                id: None,
                display_name: draft.name.as_deref(),
                window: draft.window,
                max_tokens: draft.max_tokens,
                vision: draft.vision,
                effort: draft.effort.as_deref(),
                levels: draft.levels.as_deref(),
                key: draft.key.as_deref(),
                default: draft.default,
            })
            .collect();
        self.book()
            .add_models(&first.account, &inputs)
            .map_err(said)
    }

    fn enrich_models(
        &self,
        drafts: &[ModelDraft],
    ) -> Option<atomcode_tui::providers::EnrichModelsFuture> {
        use atomcode_capabilities::provider::discovery::{catalog, DiscoveredModel};
        let account = &drafts.first()?.account;
        if !drafts.iter().any(|d| {
            d.window.is_none() || d.max_tokens.is_none() || d.vision.is_none() || d.levels.is_none()
        }) {
            return None;
        }
        let endpoint = self.load().account_endpoint(account)?;
        let base_url = endpoint.base_url?;
        let wire = endpoint.provider_type;
        if !catalog::supports_lookup(&base_url, &wire) {
            return None;
        }
        let mut drafts = drafts.to_vec();
        Some(Box::pin(async move {
            let ids: Vec<_> = drafts.iter().map(|d| d.model.trim()).collect();
            let entries = catalog::models(&base_url, &wire, &ids).await;
            for draft in &mut drafts {
                let Some(entry) = entries.iter().find(|entry| entry.id == draft.model.trim())
                else {
                    continue;
                };
                let mut metadata = DiscoveredModel {
                    id: entry.id.clone(),
                    name: draft.name.clone(),
                    context_window: draft.window,
                    max_tokens: draft.max_tokens,
                    supports_vision: draft.vision,
                    reasoning_effort: draft.effort.clone(),
                    reasoning_effort_levels: draft.levels.clone(),
                    ..Default::default()
                };
                catalog::fill_missing(&mut metadata, entry);
                draft.name = metadata.name;
                draft.window = metadata.context_window;
                draft.max_tokens = metadata.max_tokens;
                draft.vision = metadata.supports_vision;
                draft.levels = metadata.reasoning_effort_levels;
            }
            drafts
        }))
    }

    /// The panel shows every field it owns, so each one is set or cleared —
    /// while the display name, which the panel does not edit, is kept.
    fn edit_model(&self, id: &str, draft: &ModelDraft) -> Result<(), String> {
        self.book()
            .edit_model(
                id,
                &ModelEdit {
                    model: Some(&draft.model),
                    window: draft.window,
                    vision: Edit::from_option(draft.vision),
                    effort: Edit::from_option(draft.effort.as_deref()),
                    levels: Edit::from_option(draft.levels.as_deref()),
                    display_name: Edit::Keep,
                    max_tokens: Edit::from_option(draft.max_tokens),
                    reasoning_history: Edit::Keep,
                    default: draft.default,
                },
            )
            .map_err(said)
    }

    fn delete_model(&self, id: &str) -> Result<(), String> {
        self.book().delete_model(id).map_err(said)
    }

    /// The account's own listing, asked of its saved address and key — the
    /// listing the web UI's `/providers/discover-models` reads, by the same
    /// code (`atomcode_capabilities::provider::discovery`).
    fn discover(&self, account: &str) -> Option<atomcode_tui::providers::DiscoverFuture> {
        use atomcode_capabilities::provider::discovery::{
            catalog, discovery_protocol, DiscoveryTransport,
        };
        let config = self.load();
        // The service's own models; nothing to pick from here.
        if config.account_is_codingplan_managed(account) {
            return None;
        }
        let endpoint = config.account_endpoint(account)?;
        let base_url = endpoint.base_url.clone()?;
        let wire = endpoint.provider_type.clone();
        if discovery_protocol(&wire).is_none() && !catalog::supports_lookup(&base_url, &wire) {
            return None;
        }
        let transport = DiscoveryTransport {
            headers: endpoint.headers.clone(),
            api_key: endpoint.api_key.clone(),
            user_agent: endpoint.user_agent.clone(),
            skip_tls_verify: endpoint.skip_tls_verify,
        };
        Some(discovery_future(base_url, wire, transport))
    }

    fn discover_ollama(&self, endpoint: &str) -> Option<atomcode_tui::providers::DiscoverFuture> {
        Some(discovery_future(
            endpoint.to_string(),
            "ollama".into(),
            Default::default(),
        ))
    }

    /// One request to the endpoint just saved (`atomcode_capabilities::provider::probe`),
    /// resolved from the file the way a turn would resolve it: the model's own
    /// settings when a model was saved (so its name is checked too), the
    /// account's otherwise. Only the chat/completions wire is probed — the others
    /// answer other paths — and never a CodingPlan account, which `/login` set up
    /// and nobody typed.
    fn probe(&self, account: &str, selection: Option<&str>) -> Option<ProbeFuture> {
        let config = self.load();
        if config.account_is_codingplan_managed(account) {
            return None;
        }
        let (wire, target) = match selection {
            Some(selection) => {
                let resolved = config.resolve_model(Some(selection)).ok()?;
                (
                    resolved.provider_type.clone(),
                    ProbeTarget {
                        headers: resolved.headers.clone(),
                        base_url: resolved.base_url.clone()?,
                        api_key: resolved.api_key.clone(),
                        model: Some(resolved.model.clone()),
                        user_agent: resolved.user_agent.clone(),
                        skip_tls_verify: resolved.skip_tls_verify,
                    },
                )
            }
            None => {
                let endpoint = config.account_endpoint(account)?;
                (
                    endpoint.provider_type.clone(),
                    ProbeTarget {
                        headers: endpoint.headers.clone(),
                        base_url: endpoint.base_url.clone()?,
                        api_key: endpoint.api_key.clone(),
                        model: None,
                        user_agent: endpoint.user_agent.clone(),
                        skip_tls_verify: endpoint.skip_tls_verify,
                    },
                )
            }
        };
        if !matches!(wire.as_str(), "openai" | "openai-compat" | "openai_compat") {
            return None;
        }
        Some(Box::pin(async move {
            let verdict = probe_chat_endpoint(&target).await;
            (verdict.describe(), verdict.is_ok())
        }))
    }
}

/// A refusal from the shared provider book, in this screen's words.
fn said(error: BookError) -> String {
    match error {
        BookError::NameRules => tr(SMsg::ProviderNameRules).into_owned(),
        BookError::ProtocolNeedsEndpoint => tr(SMsg::ProtocolNeedsEndpoint).into_owned(),
        BookError::ModelNameEmpty => tr(SMsg::ModelNameCannotBeEmpty).into_owned(),
        BookError::ManagedAccountEdit(id) => {
            tr(SMsg::ManagedCannotEditUseLogin { id: &id }).into_owned()
        }
        BookError::ManagedAccountDelete(id) => {
            tr(SMsg::ManagedCannotDeleteUseLogout { id: &id }).into_owned()
        }
        BookError::ManagedAccountModels(account) => {
            tr(SMsg::AccountModelsManaged { account: &account }).into_owned()
        }
        BookError::ManagedModelEdit(id) => tr(SMsg::ManagedCannotEdit { id: &id }).into_owned(),
        BookError::ManagedModelDelete(id) => tr(SMsg::ManagedCannotDelete { id: &id }).into_owned(),
        BookError::NotFound(id) => tr(SMsg::NotInConfig { id: &id }).into_owned(),
        BookError::IdTaken(id) => tr(SMsg::IdAlreadyInConfig { id: &id }).into_owned(),
        BookError::ModelExists(model) => {
            tr(SMsg::ModelAlreadyUnderAccount { model: &model }).into_owned()
        }
        BookError::LegacyNoDisplayName(id) => {
            tr(SMsg::LegacyHasNoDisplayName { id: &id }).into_owned()
        }
        BookError::Write(why) => why,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_a_deepseek_messages_account_preserves_its_protocol() {
        let config: Config = toml::from_str(
            r#"
[provider_accounts.native]
provider = "deepseek-messages"
api_key = "key"
"#,
        )
        .unwrap();
        let rows = accounts(&config);
        let native = rows.iter().find(|row| row.id == "native").unwrap().clone();
        let view = ProvidersView::new(rows, models(&config), protocols(), vec![]);
        let form = atomcode_tui::providers::AccountForm::edit(&view, &native);
        assert_eq!(form.protocol_label(&view), "DeepSeek Messages");
    }

    /// A file in the shape a real one is in: one legacy flat entry, one
    /// new-schema account with two models under it, and a default.
    const MIXED: &str = r#"# hand written
default_model = "mine/a"

[providers.deepseek]
type = "openai"
model = "deepseek-chat"
api_key = "sk-legacy"
base_url = "https://api.deepseek.com/v1"

[provider_accounts.mine]
provider = "openai-compatible"
base_url = "https://one.example.com/v1"
api_key = "sk-one"

[models."mine/a"]
account = "mine"
model = "a"
context_window = 128000

[models."mine/b"]
account = "mine"
model = "b"
context_window = 64000
"#;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "atomcode-providers-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).expect("scratch");
        let path = dir.join("config.toml");
        std::fs::write(&path, MIXED).expect("fixture");
        path
    }

    fn port(name: &str) -> (Arc<ConfigProviders>, PathBuf) {
        let path = scratch(name);
        (ConfigProviders::new(path.clone()), path)
    }

    /// `/openrouter`'s free models come in OpenRouter's ranking, and the list
    /// shows them in it — not by name. The person's own models on the account
    /// have no rank and follow, by name.
    #[test]
    fn ranked_models_are_listed_in_their_rank() {
        let path = scratch("ranked");
        let mut file = text(&path);
        file.push_str(
            r#"
[provider_accounts.openrouter]
provider = "openrouter"
api_key = "sk-or"

[models."openrouter/aaa-mine"]
account = "openrouter"
model = "aaa-mine"
context_window = 8000

[models."openrouter/zeta:free"]
account = "openrouter"
model = "zeta:free"
context_window = 8000
origin = "openrouter-free"
rank = 1

[models."openrouter/alpha:free"]
account = "openrouter"
model = "alpha:free"
context_window = 8000
origin = "openrouter-free"
rank = 2
"#,
        );
        std::fs::write(&path, file).expect("fixture");
        let config = Config::load(&path).expect("loads");
        let listed: Vec<String> = models(&config)
            .into_iter()
            .filter(|m| m.account == "openrouter")
            .map(|m| m.model)
            .collect();
        assert_eq!(listed, vec!["zeta:free", "alpha:free", "aaa-mine"]);
    }

    fn text(path: &PathBuf) -> String {
        std::fs::read_to_string(path).expect("the file is there")
    }

    #[test]
    fn configured_accounts_precede_the_prioritised_vendor_offers() {
        let (port, _) = port("preset-priority");
        let rows = port.rows();
        assert_eq!(rows.accounts()[0].id, "mine");
        assert!(rows.accounts()[0].configured);
        let offers = rows
            .accounts()
            .iter()
            .filter(|row| !row.configured)
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            &offers[..21],
            &[
                "deepseek",
                "zhipu",
                "zhipu-coding",
                "openrouter",
                "taotoken",
                "minimax",
                "minimax-token-plan",
                "moonshot",
                "kimi-code",
                "aliyun",
                "aliyun-token-plan",
                "aliyun-coding",
                "xiaomi-mimo",
                "xiaomi-token-plan",
                "longcat",
                "volcengine",
                "volcengine-coding",
                "tencent-tokenhub",
                "tencent-token-plan",
                "tencent-coding",
                "siliconflow",
            ]
        );
    }

    /// The bug this module was written to end: `/provider` used to read
    /// `config.providers` — the legacy flat table — so an account in the new
    /// schema was invisible to it. Point this at `config.providers` again and
    /// `mine` disappears while its two models stay on the other list.
    #[test]
    fn an_account_in_the_new_schema_is_listed() {
        let (port, _path) = port("new-schema");
        let view = port.rows();
        let ids: Vec<&str> = view
            .accounts()
            .iter()
            .filter(|a| a.configured)
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(ids, vec!["mine"], "the account, not the flat entry");
        let models: Vec<&str> = view.models().iter().map(|m| m.id.as_str()).collect();
        assert!(
            models.contains(&"mine/a") && models.contains(&"mine/b"),
            "its models are listed: {models:?}"
        );
        // And the legacy flat entry is still reachable — as what it is, one
        // selectable model rather than an account with models under it.
        assert!(models.contains(&"deepseek"), "{models:?}");
    }

    /// A gateway that serves its API under `/v1` and its web page everywhere
    /// else, the way One API / New API do.
    async fn gateway_under_v1() -> std::net::SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]);
                    let (status, kind, body) = if head.starts_with("POST /v1/chat/completions") {
                        (
                            "400 Bad Request",
                            "application/json",
                            r#"{"error":{"message":"messages is empty"}}"#,
                        )
                    } else {
                        ("200 OK", "text/html", "<!doctype html><html></html>")
                    };
                    let reply = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        addr
    }

    /// The reported mistake, caught where it is made: an account saved with a
    /// base_url missing its `/v1`. The check says it does not answer, and names
    /// the base_url that does.
    #[tokio::test]
    async fn an_account_saved_without_its_v1_is_told_so_and_which_url_answers() {
        let addr = gateway_under_v1().await;
        let (port, path) = port("probe-v1");
        std::fs::write(
            &path,
            format!(
                "[provider_accounts.gw]\nprovider = \"openai-compatible\"\nbase_url = \"http://{addr}\"\napi_key = \"sk-gw\"\n"
            ),
        )
        .unwrap();
        let (said, fine) = port
            .probe("gw", None)
            .expect("an OpenAI-compatible account is checked")
            .await;
        assert!(!fine, "{said}");
        assert!(said.contains(&format!("http://{addr}/v1")), "{said}");

        // Fixed, the same check says it answers.
        std::fs::write(
            &path,
            format!(
                "[provider_accounts.gw]\nprovider = \"openai-compatible\"\nbase_url = \"http://{addr}/v1\"\napi_key = \"sk-gw\"\n"
            ),
        )
        .unwrap();
        let (said, fine) = port.probe("gw", None).unwrap().await;
        assert!(fine, "{said}");
    }

    /// Only the chat/completions wire is checked: an Anthropic account answers
    /// another path, and a probe of it would report a working account as broken.
    #[test]
    fn an_account_on_another_wire_is_not_probed() {
        let (port, path) = port("probe-anthropic");
        std::fs::write(
            &path,
            "[provider_accounts.cl]\nprovider = \"anthropic-compatible\"\nbase_url = \"https://example.com\"\napi_key = \"sk\"\n",
        )
        .unwrap();
        assert!(port.probe("cl", None).is_none());
        assert!(port.probe("nobody", None).is_none());
    }

    /// CodingPlan accounts are `/login`'s, not typed: there is nothing to fetch
    /// a listing from, and the Ctrl+F flow answers by not offering one.
    #[test]
    fn a_codingplan_account_is_not_discovered() {
        let (port, path) = port("discover-codingplan");
        std::fs::write(
            &path,
            "[provider_accounts.AtomGit]\nprovider = \"openai-compatible\"\nbase_url = \"https://gateway.example.com/v1\"\n",
        )
        .unwrap();
        assert!(port.discover("AtomGit").is_none());
    }

    /// A wire this build has no listing for keeps the picker closed — the
    /// model is typed, as it was before discovery existed.
    #[test]
    fn an_unsupported_wire_is_not_discovered() {
        let (port, path) = port("discover-unsupported");
        std::fs::write(
            &path,
            "[providers.odd]\ntype = \"custom\"\nbase_url = \"https://example.com/v1\"\napi_key = \"sk\"\n",
        )
        .unwrap();
        assert!(port.discover("odd").is_none());
    }

    /// No address, no listing to ask for — and an account the file does not
    /// have is answered the same way.
    #[test]
    fn an_account_without_a_base_url_is_not_discovered() {
        let (port, path) = port("discover-no-url");
        std::fs::write(
            &path,
            "[providers.bare]\ntype = \"openai\"\napi_key = \"sk\"\n",
        )
        .unwrap();
        assert!(port.discover("bare").is_none());
        assert!(port.discover("nobody").is_none());
    }

    /// A typed OpenAI-compatible account does offer its listing — the future
    /// exists and is bound to that account's own address and key.
    #[test]
    fn a_discoverable_account_offers_a_listing() {
        let (port, path) = port("discover-offered");
        std::fs::write(
            &path,
            "[provider_accounts.mine]\nprovider = \"openai-compatible\"\nbase_url = \"https://one.example.com/v1\"\napi_key = \"sk-one\"\n",
        )
        .unwrap();
        assert!(port.discover("mine").is_some());
    }

    /// Nothing that crosses the seam carries a key, however the row is printed.
    #[test]
    fn a_credential_never_leaves_the_port() {
        let (port, _path) = port("no-credential");
        let view = port.rows();
        let drawn = format!("{:?}{:?}", view.accounts(), view.models());
        assert!(!drawn.contains("sk-one"), "{drawn}");
        assert!(!drawn.contains("sk-legacy"), "{drawn}");
        let mine = view.account("mine").expect("the account is listed");
        assert!(mine.has_key, "that it has one is all that crosses");
    }

    #[test]
    fn what_a_person_could_set_up_is_offered_beside_what_they_have() {
        let (port, _path) = port("offers");
        let view = port.rows();
        let offers: Vec<&str> = view
            .accounts()
            .iter()
            .filter(|a| !a.configured)
            .map(|a| a.id.as_str())
            .collect();
        assert!(!offers.is_empty(), "there are vendors to offer");
        assert!(
            !offers.contains(&"openai-compatible"),
            "the custom endpoints are reached through add, not offered: {offers:?}"
        );
    }

    #[test]
    fn adding_an_account_writes_it_and_leaves_the_file_alone() {
        let (port, path) = port("add");
        let id = port
            .add_account(&AccountDraft {
                name: "My Vendor!".into(),
                protocol: "openai-compatible".into(),
                endpoint: "https://two.example.com/v1".into(),
                key: Some("sk-two".into()),
            })
            .expect("it writes");
        assert_eq!(id, "My-Vendor", "an id a TOML table can be keyed by");
        let out = text(&path);
        assert!(out.starts_with("# hand written"), "{out}");
        assert!(out.contains("[provider_accounts.My-Vendor]"), "{out}");
        assert!(out.contains(r#"api_key = "sk-two""#), "{out}");
        assert!(
            out.contains(r#"api_key = "sk-one""#),
            "and the old one: {out}"
        );
    }

    #[test]
    fn an_endpoint_this_protocol_has_no_default_for_is_required() {
        let (port, _path) = port("endpoint");
        let refused = port.add_account(&AccountDraft {
            name: "x".into(),
            protocol: "openai-compatible".into(),
            endpoint: "  ".into(),
            key: None,
        });
        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn a_name_that_sanitises_to_nothing_is_refused_rather_than_written() {
        let (port, _path) = port("empty-name");
        assert!(port
            .add_account(&AccountDraft {
                name: "！！！".into(),
                protocol: "ollama".into(),
                endpoint: String::new(),
                key: None,
            })
            .is_err());
    }

    #[test]
    fn a_second_account_by_the_same_name_gets_its_own_id() {
        let (port, _path) = port("collide");
        let draft = AccountDraft {
            name: "mine".into(),
            protocol: "openai-compatible".into(),
            endpoint: "https://three.example.com/v1".into(),
            key: None,
        };
        assert_eq!(port.add_account(&draft).unwrap(), "mine-2");
    }

    #[test]
    fn an_edit_with_no_key_typed_keeps_the_stored_one() {
        let (port, path) = port("keep-key");
        port.edit_account(
            "mine",
            &AccountDraft {
                name: String::new(),
                protocol: "openai-compatible".into(),
                endpoint: "https://moved.example.com/v1".into(),
                key: None,
            },
        )
        .expect("it writes");
        let out = text(&path);
        assert!(out.contains("https://moved.example.com/v1"), "{out}");
        assert!(out.contains(r#"api_key = "sk-one""#), "{out}");
    }

    /// The guard tuix keeps as `vendor_changed`: a person who opens a
    /// `deepseek` entry, changes the endpoint and saves must not find their
    /// vendor rewritten to the generic protocol the toggle happened to be on.
    #[test]
    fn leaving_the_protocol_alone_does_not_rewrite_the_vendor() {
        let (port, path) = port("vendor");
        port.edit_account(
            "deepseek",
            &AccountDraft {
                name: String::new(),
                // The protocol `deepseek` already speaks.
                protocol: "openai-compatible".into(),
                endpoint: "https://api.deepseek.com/v2".into(),
                key: None,
            },
        )
        .expect("it writes");
        let out = text(&path);
        assert!(out.contains(r#"type = "openai""#), "the wire stays: {out}");
        assert!(out.contains("https://api.deepseek.com/v2"), "{out}");
    }

    /// Moving an account to a protocol that has no credential of its own takes
    /// the old key **out** of the file. An `api_key = ""` left behind is not
    /// "no credential": it is one whose value is empty, which is what would go
    /// out on the wire.
    #[test]
    fn moving_to_a_keyless_protocol_takes_the_credential_out() {
        let (port, path) = port("keyless");
        port.edit_account(
            "mine",
            &AccountDraft {
                name: String::new(),
                protocol: "ollama".into(),
                endpoint: "http://localhost:11434".into(),
                key: None,
            },
        )
        .expect("it writes");
        let out = text(&path);
        assert!(out.contains(r#"provider = "ollama""#), "{out}");
        assert!(
            !out.contains(r#"api_key = "sk-one""#) && !out.contains(r#"api_key = """#),
            "gone, not blanked: {out}"
        );
        // And the other account's is untouched.
        assert!(out.contains(r#"api_key = "sk-legacy""#), "{out}");
    }

    #[test]
    fn deleting_an_account_takes_its_models_and_the_default_it_left_dangling() {
        let (port, path) = port("delete");
        port.delete_account("mine").expect("it writes");
        let out = text(&path);
        assert!(!out.contains("[provider_accounts.mine]"), "{out}");
        assert!(!out.contains(r#"[models."mine/a"]"#), "{out}");
        assert!(!out.contains(r#"[models."mine/b"]"#), "{out}");
        assert!(
            !out.contains("default_model"),
            "a default pointing at what is gone is a session that will not start: {out}"
        );
        assert!(
            out.contains("[providers.deepseek]"),
            "and nothing else: {out}"
        );
    }

    #[test]
    fn deleting_a_model_leaves_its_account_standing() {
        let (port, path) = port("delete-model");
        port.delete_model("mine/b").expect("it writes");
        let out = text(&path);
        assert!(!out.contains(r#"[models."mine/b"]"#), "{out}");
        assert!(out.contains(r#"[models."mine/a"]"#), "{out}");
        assert!(out.contains("[provider_accounts.mine]"), "{out}");
        assert!(
            out.contains(r#"default_model = "mine/a""#),
            "still resolves: {out}"
        );
    }

    #[test]
    fn discovered_capabilities_are_persisted_together_without_setting_a_new_default() {
        let (port, path) = port("discovered-capabilities");
        let id = port
            .add_model(&ModelDraft {
                account: "mine".into(),
                model: "flash".into(),
                name: Some("Flash".into()),
                window: Some(1048576),
                max_tokens: Some(393216),
                vision: Some(true),
                effort: Some("high".into()),
                levels: Some(vec!["low".into(), "high".into(), "max".into()]),
                use_now: true,
                ..Default::default()
            })
            .unwrap();
        let config = Config::load(&path).unwrap();
        let model = &config.models[&id];
        assert_eq!(model.context_window, 1048576);
        assert_eq!(model.max_tokens, Some(393216));
        assert_eq!(model.supports_vision, Some(true));
        assert_eq!(model.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(model.display_name.as_deref(), Some("Flash"));
        assert_eq!(
            config.effective_model_selection().as_deref(),
            Some("mine/a")
        );
    }

    #[test]
    fn adding_a_model_names_it_after_its_account_and_can_take_the_session_with_it() {
        let (port, path) = port("add-model");
        let id = port
            .add_model(&ModelDraft {
                account: "mine".into(),
                model: "c".into(),
                window: Some(32_000),
                vision: Some(true),
                effort: Some("high".into()),
                levels: Some(vec!["low".into(), "high".into()]),
                default: true,
                key: None,
                ..Default::default()
            })
            .expect("it writes");
        assert_eq!(id, "mine/c");
        let out = text(&path);
        assert!(out.contains(r#"[models."mine/c"]"#), "{out}");
        assert!(out.contains("context_window = 32000"), "{out}");
        assert!(out.contains("supports_vision = true"), "{out}");
        assert!(
            out.contains(r#"reasoning_effort_levels = ["low", "high"]"#),
            "{out}"
        );
        assert!(out.contains(r#"default_model = "mine/c""#), "{out}");
    }

    #[test]
    fn selected_models_are_written_atomically_and_keep_their_capabilities() {
        let (port, path) = port("batch-models");
        let drafts = vec![
            ModelDraft {
                account: "mine".into(),
                model: "flash".into(),
                window: Some(1_000_000),
                vision: Some(true),
                ..Default::default()
            },
            ModelDraft {
                account: "mine".into(),
                model: "pro".into(),
                window: Some(256_000),
                max_tokens: Some(32000),
                vision: Some(false),
                ..Default::default()
            },
        ];
        let ids = port.add_models(&drafts).unwrap();
        assert_eq!(ids, vec!["mine/flash", "mine/pro"]);
        let config = port.load();
        assert_eq!(config.models[&ids[0]].context_window, 1_000_000);
        assert_eq!(config.models[&ids[1]].context_window, 256_000);
        let before = text(&path);
        let invalid = vec![
            ModelDraft {
                account: "mine".into(),
                model: "new".into(),
                ..Default::default()
            },
            drafts[0].clone(),
        ];
        assert!(port.add_models(&invalid).is_err());
        assert_eq!(
            text(&path),
            before,
            "a duplicate cannot partially save a batch"
        );
        assert!(port
            .add_models(&[
                drafts[0].clone(),
                ModelDraft {
                    account: "other".into(),
                    model: "x".into(),
                    ..Default::default()
                }
            ])
            .is_err());
        assert_eq!(text(&path), before);
    }

    /// Picking a vendor off the offers and giving it a model is what configures
    /// it: the account is written on the way past, with the preset's endpoint.
    #[test]
    fn adding_a_model_to_an_offer_configures_its_account_too() {
        let (port, path) = port("materialise");
        // The fixture also has a legacy DeepSeek account. Its catalog offer
        // is not a new account, regardless of where display priority puts it.
        let existing = port.load().logical_accounts();
        let offer = port
            .rows()
            .accounts()
            .iter()
            .find(|a| !a.configured && !existing.contains_key(&a.id))
            .map(|a| a.id.clone())
            .expect("there is an offer");
        port.add_model(&ModelDraft {
            account: offer.clone(),
            model: "some-model".into(),
            window: None,
            vision: None,
            effort: None,
            levels: None,
            default: false,
            key: Some("sk-offer".into()),
            ..Default::default()
        })
        .expect("it writes");
        let out = text(&path);
        assert!(
            out.contains(&format!("[provider_accounts.{offer}]")),
            "{out}"
        );
        assert!(out.contains(r#"api_key = "sk-offer""#), "{out}");
        assert!(
            out.contains("context_window"),
            "a window was decided: {out}"
        );
    }

    /// What the first real run of the panel lost: saving a model with "use it
    /// now" ticked rewrites `default_model`, and rewriting a key that is already
    /// there used to take the comment above it with it.
    #[test]
    fn taking_the_session_to_a_new_model_keeps_the_comment_above_the_default() {
        let (port, path) = port("comment");
        port.add_model(&ModelDraft {
            account: "mine".into(),
            model: "c".into(),
            window: None,
            vision: None,
            effort: None,
            levels: None,
            default: true,
            key: None,
            ..Default::default()
        })
        .expect("it writes");
        let out = text(&path);
        assert!(out.starts_with("# hand written"), "{out}");
        assert!(out.contains(r#"default_model = "mine/c""#), "{out}");
    }

    #[test]
    fn output_budget_round_trips_through_edit_form_and_can_be_cleared() {
        use atomcode_tui::providers::{Form, ModelForm, Panel, Step};
        use atomcode_tui::surface::{Key, KeyPress};
        for id in ["mine/a", "deepseek"] {
            let (port, path) = port("output-budget");
            let row = port
                .rows()
                .models()
                .iter()
                .find(|row| row.id == id)
                .unwrap()
                .clone();
            let mut draft = ModelDraft {
                account: row.account.clone(),
                model: row.model.clone(),
                window: (row.window > 0).then_some(row.window),
                max_tokens: Some(393216),
                ..Default::default()
            };
            port.edit_model(id, &draft).unwrap();
            let view = port.rows();
            let row = view.models().iter().find(|row| row.id == id).unwrap();
            assert_eq!(row.max_tokens, Some(393216));
            let mut panel = Panel::new();
            panel.form = Some(Form::Model(ModelForm::edit(&view, row).unwrap()));
            let Step::SaveModel {
                draft: unchanged, ..
            } = atomcode_tui::providers::key(
                &view,
                &mut panel,
                &mut String::new(),
                KeyPress::plain(Key::Enter),
            )
            else {
                panic!("edit form saves")
            };
            port.edit_model(id, &unchanged).unwrap();
            assert_eq!(
                port.rows()
                    .models()
                    .iter()
                    .find(|row| row.id == id)
                    .unwrap()
                    .max_tokens,
                Some(393216)
            );
            draft.max_tokens = Some(4096);
            port.edit_model(id, &draft).unwrap();
            assert!(text(&path).contains("max_tokens = 4096"));
            draft.max_tokens = None;
            port.edit_model(id, &draft).unwrap();
            assert!(!text(&path).contains("max_tokens"));
            assert_eq!(
                port.rows()
                    .models()
                    .iter()
                    .find(|row| row.id == id)
                    .unwrap()
                    .max_tokens,
                None
            );
            assert!(text(&path).contains("sk-legacy"));
            assert!(text(&path).contains("sk-one"));
        }
    }

    #[test]
    fn a_legacy_entry_is_edited_as_the_one_thing_it_is() {
        let (port, path) = port("legacy-model");
        port.edit_model(
            "deepseek",
            &ModelDraft {
                account: "deepseek".into(),
                model: "deepseek-reasoner".into(),
                window: Some(96_000),
                vision: None,
                effort: None,
                levels: None,
                default: false,
                key: None,
                ..Default::default()
            },
        )
        .expect("it writes");
        let out = text(&path);
        assert!(out.contains(r#"model = "deepseek-reasoner""#), "{out}");
        assert!(out.contains("context_window = 96000"), "{out}");
        assert!(
            out.contains(r#"api_key = "sk-legacy""#),
            "its credential is untouched: {out}"
        );
        assert!(
            !out.contains(r#"[models."deepseek"]"#),
            "and it is not silently migrated into the new schema: {out}"
        );
    }

    #[test]
    fn a_model_that_is_not_there_is_refused_rather_than_created() {
        let (port, _path) = port("missing");
        assert!(port
            .edit_model(
                "nope/x",
                &ModelDraft {
                    account: "mine".into(),
                    model: "x".into(),
                    window: None,
                    vision: None,
                    effort: None,
                    levels: None,
                    default: false,
                    key: None,
                    ..Default::default()
                },
            )
            .is_err());
        assert!(port.delete_model("nope/x").is_err());
        assert!(port.delete_account("nope").is_err());
    }
}
