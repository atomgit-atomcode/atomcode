//! Adding, editing and deleting provider accounts and model profiles — the
//! decisions, once, for every screen that offers them.
//!
//! [`crate::provider_edit`] knows how to put a key into the file; this knows
//! *which* keys a gesture means: what id a new account gets, that an offer
//! picked off a list becomes an account the moment a model is added to it, that
//! leaving the protocol alone must not rewrite `deepseek` into
//! `openai-compatible`, that a deleted account takes its models with it, that a
//! default left pointing at something gone is taken out. The terminal's
//! `/provider` panel and the web page's model settings both ask here, so the
//! two cannot come to disagree about what "add a model" does to a file — and
//! both write by patching the document, so a person's comments, ordering and
//! hand-written keys survive whichever one they used.
//!
//! What it does not do is say anything to a person: a refusal is a
//! [`BookError`], and each screen words it in its own catalog (a terminal line,
//! an HTTP status and message).

use std::path::PathBuf;

use crate::config::provider::default_context_window_for;
use crate::config::provider_preset::{self, AuthKind};
use crate::config::{is_codingplan_provider_name, Config};
use crate::provider_edit::{self, AccountPatch, Edit, KeyWrite, ModelPatch};
use crate::store::ConfigStore;

/// Why a change was refused. Each screen words it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookError {
    /// The name has nothing an id can be made from.
    NameRules,
    /// This protocol has no endpoint of its own, and none was given.
    ProtocolNeedsEndpoint,
    /// The model name is empty.
    ModelNameEmpty,
    /// A CodingPlan account: `/login` owns it.
    ManagedAccountEdit(String),
    /// A CodingPlan account: `/logout` takes it away.
    ManagedAccountDelete(String),
    /// A CodingPlan account's model list is the gateway's.
    ManagedAccountModels(String),
    /// A CodingPlan model.
    ManagedModelEdit(String),
    ManagedModelDelete(String),
    /// Nothing by this id in the file.
    NotFound(String),
    /// An id the caller chose is already in the file (any case, for accounts).
    IdTaken(String),
    /// The account already has this model.
    ModelExists(String),
    /// A legacy `[providers.*]` entry is keyed by its name: there is no display
    /// name to set.
    LegacyNoDisplayName(String),
    /// The file could not be read or written.
    Write(String),
}

/// A new account.
#[derive(Clone, Debug, Default)]
pub struct AccountInput<'a> {
    pub headers: Option<&'a crate::provider_headers::HeaderChanges>,
    /// What the id is made from; sanitised, and suffixed when taken.
    pub name: &'a str,
    /// A preset (`deepseek`) or protocol (`openai-compatible`) id.
    pub protocol: &'a str,
    pub display_name: Option<&'a str>,
    /// Empty, or the preset's own default, stores nothing: the build's default
    /// keeps following the build.
    pub endpoint: &'a str,
    /// Empty stores nothing.
    pub key: Option<&'a str>,
    /// `name` is the id as chosen: taken is [`BookError::IdTaken`], not a
    /// silent `-2` the person did not ask for.
    pub exact_id: bool,
}

/// An edit to an account's connection.
#[derive(Clone, Debug, Default)]
pub struct AccountEdit<'a> {
    pub headers: Option<&'a crate::provider_headers::HeaderChanges>,
    /// `None` keeps the protocol it speaks.
    pub protocol: Option<&'a str>,
    /// `None` keeps the stored endpoint; empty goes back to the preset's own.
    pub endpoint: Option<&'a str>,
    /// Empty keeps the stored key.
    pub key: Option<&'a str>,
    pub display_name: Edit<&'a str>,
}

/// A new model.
#[derive(Clone, Debug, Default)]
pub struct ModelInput<'a> {
    pub account: &'a str,
    pub model: &'a str,
    /// A selection id the caller chose; `None` is `<account>/<model>`.
    pub id: Option<&'a str>,
    pub display_name: Option<&'a str>,
    /// `None` is the protocol's default window.
    pub window: Option<usize>,
    pub max_tokens: Option<usize>,
    pub vision: Option<bool>,
    pub effort: Option<&'a str>,
    pub levels: Option<&'a [String]>,
    /// A key typed beside the model, for an account that has none yet.
    pub key: Option<&'a str>,
    /// Make this the model new sessions start on.
    pub default: bool,
}

/// An edit to one model's own settings. Never touches its account.
#[derive(Clone, Debug, Default)]
pub struct ModelEdit<'a> {
    /// `None` keeps the model it runs.
    pub model: Option<&'a str>,
    /// `None` keeps the window it has.
    pub window: Option<usize>,
    pub vision: Edit<bool>,
    pub effort: Edit<&'a str>,
    pub levels: Edit<&'a [String]>,
    pub display_name: Edit<&'a str>,
    pub max_tokens: Edit<usize>,
    pub reasoning_history: Edit<&'a str>,
    pub default: bool,
}

/// The configuration file's provider half, read and written.
///
/// Holds the path, not a loaded `Config`: anything else may write the file, and
/// every decision here is made against what is on disk now.
#[derive(Clone, Debug)]
pub struct ProviderBook {
    path: PathBuf,
}

impl ProviderBook {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The file a running product reads.
    pub fn default_book() -> Self {
        Self::new(Config::default_path())
    }

    /// The file as the build would use it. A file that will not parse reads as
    /// the defaults: a screen must still be able to show what is there.
    pub fn load(&self) -> Config {
        Config::load(&self.path).unwrap_or_default()
    }

    /// One patch, under the lock every config transaction takes, whose
    /// decisions are made **inside** that lock against the file as it is then.
    /// Decided from a read taken before it, an edit could bring back an account
    /// another process had just deleted, and two adds could pick one id. A
    /// refusal decided in there comes back as itself, with nothing written.
    fn write<F>(&self, mutate: F) -> Result<Config, BookError>
    where
        F: FnOnce(&mut toml_edit::DocumentMut, &Config) -> Result<(), BookError>,
    {
        let mut refused: Option<BookError> = None;
        let result = ConfigStore::new(self.path.clone()).update_document_with_snapshot(
            |document, snapshot| {
                let absent = Config::default();
                let config = snapshot.map_or(&absent, |snapshot| &snapshot.config);
                mutate(document, config).map_err(|error| {
                    refused = Some(error);
                    anyhow::anyhow!("refused")
                })
            },
        );
        match (result, refused) {
            (_, Some(error)) => Err(error),
            (Ok(commit), None) => Ok(commit.snapshot.config),
            (Err(error), None) => Err(BookError::Write(format!("{error:#}"))),
        }
    }

    pub fn add_account(&self, input: &AccountInput<'_>) -> Result<String, BookError> {
        self.create_account(input, &[]).map(|(id, _)| id)
    }

    /// An account and its models, in one write: a page that collects both in one
    /// form must not leave an account with no models behind when the second half
    /// fails. `models[*].account` is ignored — they hang off the new account.
    ///
    /// Returns the account id and the model ids, in order.
    pub fn create_account(
        &self,
        input: &AccountInput<'_>,
        models: &[ModelInput<'_>],
    ) -> Result<(String, Vec<String>), BookError> {
        self.create_account_with_api_key_policy(input, models, false)
    }

    /// Create an imported account with credentials bound to its own settings.
    pub fn create_imported_account(
        &self,
        input: &AccountInput<'_>,
        models: &[ModelInput<'_>],
    ) -> Result<(String, Vec<String>), BookError> {
        self.create_account_with_api_key_policy(input, models, true)
    }

    fn create_account_with_api_key_policy(
        &self,
        input: &AccountInput<'_>,
        models: &[ModelInput<'_>],
        disable_api_key_fallback: bool,
    ) -> Result<(String, Vec<String>), BookError> {
        let preset = provider_preset::preset_or_compatible(input.protocol);
        if input.endpoint.trim().is_empty() && preset.default_base_url.is_none() {
            return Err(BookError::ProtocolNeedsEndpoint);
        }
        if models.iter().any(|m| m.model.trim().is_empty()) {
            return Err(BookError::ModelNameEmpty);
        }
        let base = base_id(input.name)?;
        let endpoint = endpoint_override(input.endpoint, preset.id);
        let key = written_key(input.key);
        let display_name = input
            .display_name
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let wire = preset.provider_type.wire();
        let exact = input.exact_id;
        let mut made: (String, Vec<String>) = Default::default();
        self.write(|document, _| {
            let mut taken = table_keys(document, "provider_accounts");
            taken.extend(table_keys(document, "providers"));
            let id = if exact {
                if taken.iter().any(|t| t.eq_ignore_ascii_case(&base)) {
                    return Err(BookError::IdTaken(base.clone()));
                }
                base.clone()
            } else {
                free_id(&base, |candidate| taken.iter().any(|t| t == candidate))
            };
            let planned = plan_models(document, &id, wire, models, false)?;
            provider_edit::put_account(
                document,
                &id,
                &AccountPatch {
                    provider: preset.id,
                    base_url: endpoint,
                    api_key: key,
                    headers: input.headers,
                    display_name: match display_name {
                        Some(name) => Edit::Set(name),
                        None => Edit::Keep,
                    },
                },
            )
            .map_err(written)?;
            if disable_api_key_fallback {
                provider_edit::disable_account_api_key_fallback(document, &id).map_err(written)?;
            }
            write_planned(document, &id, &planned).map_err(written)?;
            made = (id, planned.into_iter().map(|p| p.id).collect());
            Ok(())
        })?;
        Ok(made)
    }

    pub fn edit_account(&self, id: &str, edit: &AccountEdit<'_>) -> Result<(), BookError> {
        self.write(|document, config| {
            if config.account_is_codingplan_managed(id) {
                return Err(BookError::ManagedAccountEdit(id.to_string()));
            }
            let key = written_key(edit.key);
            let Some(account) = config.provider_accounts.get(id) else {
                let Some(entry) = config.providers.get(id) else {
                    return Err(BookError::NotFound(id.to_string()));
                };
                if matches!(edit.display_name, Edit::Set(_)) {
                    return Err(BookError::LegacyNoDisplayName(id.to_string()));
                }
                let moved = moved_to(&entry.provider_type, edit.protocol);
                let endpoint = edit.endpoint.map(str::trim).filter(|e| !e.is_empty());
                provider_edit::patch_legacy_provider(
                    document,
                    id,
                    moved.map(|preset| preset.provider_type.wire()),
                    endpoint,
                    key_after_move(key, moved),
                )
                .map_err(written)?;
                return provider_edit::put_headers(document, "providers", id, edit.headers)
                    .map_err(written);
            };
            // A stored account may name a vendor preset (`deepseek`) that speaks
            // the protocol asked for. Leaving the protocol where it was must not
            // rewrite `deepseek` into `openai-compatible`, so the wire is
            // compared rather than the id.
            let moved = moved_to(&account.provider, edit.protocol);
            let provider = moved.map_or(account.provider.as_str(), |preset| preset.id);
            let endpoint = edit
                .endpoint
                .or(account.base_url.as_deref())
                .and_then(|endpoint| endpoint_override(endpoint, provider));
            // A protocol with no endpoint of its own, and none stored: every
            // model on the account would stop resolving.
            if endpoint.is_none()
                && provider_preset::preset_or_compatible(provider)
                    .default_base_url
                    .is_none()
            {
                return Err(BookError::ProtocolNeedsEndpoint);
            }
            provider_edit::put_account(
                document,
                id,
                &AccountPatch {
                    provider,
                    base_url: endpoint,
                    api_key: key_after_move(key, moved),
                    headers: edit.headers,
                    display_name: edit.display_name,
                },
            )
            .map_err(written)
        })
        .map(|_| ())
    }

    /// An account and every model under it. A model profile pointing at an
    /// account that is gone is a selection that cannot resolve.
    pub fn delete_account(&self, id: &str) -> Result<(), BookError> {
        self.write(|document, config| {
            if config.account_is_codingplan_managed(id) {
                return Err(BookError::ManagedAccountDelete(id.to_string()));
            }
            if !config.provider_accounts.contains_key(id) && !config.providers.contains_key(id) {
                return Err(BookError::NotFound(id.to_string()));
            }
            provider_edit::remove_account(document, id);
            provider_edit::remove_legacy_provider(document, id);
            for (model_id, model) in &config.models {
                if model.account == id {
                    provider_edit::remove_model(document, model_id);
                }
            }
            self.drop_dangling_default(document)
        })
        .map(|_| ())
    }

    pub fn add_model(&self, input: &ModelInput<'_>) -> Result<String, BookError> {
        self.add_models(input.account, std::slice::from_ref(input))
            .map(|mut ids| ids.remove(0))
    }

    /// Several models under one account, in one write. `models[*].account` is
    /// ignored in favour of `account`.
    ///
    /// An offer — a preset id with no account in the file yet — becomes an
    /// account here: adding a model to it is the gesture that turns "this build
    /// knows about deepseek" into "you have one".
    ///
    /// A model the account already has (or one named twice in the batch) is
    /// refused rather than added as a second row with a `-2` id.
    pub fn add_models(
        &self,
        account: &str,
        models: &[ModelInput<'_>],
    ) -> Result<Vec<String>, BookError> {
        if models.is_empty() || models.iter().any(|m| m.model.trim().is_empty()) {
            return Err(BookError::ModelNameEmpty);
        }
        // A key typed beside a model is the account's; the first one wins.
        let key = written_key(models.iter().find_map(|m| m.key));
        let mut made: Vec<String> = Vec::new();
        self.write(|document, config| {
            if config.account_is_codingplan_managed(account) {
                return Err(BookError::ManagedAccountModels(account.to_string()));
            }
            let preset_id = config
                .logical_accounts()
                .get(account)
                .map(|account| account.provider.clone())
                .unwrap_or_else(|| account.to_string());
            let preset = provider_preset::preset_or_compatible(&preset_id);
            let wire = preset.provider_type.wire();
            let in_schema = table_keys(document, "provider_accounts")
                .iter()
                .any(|t| t == account);
            let legacy = table_keys(document, "providers")
                .iter()
                .any(|t| t == account);
            if !in_schema && !legacy {
                provider_edit::put_account(
                    document,
                    account,
                    &AccountPatch {
                        provider: preset.id,
                        base_url: preset.default_base_url,
                        api_key: key,
                        headers: None,
                        display_name: Edit::Keep,
                    },
                )
                .map_err(written)?;
            } else if matches!(key, KeyWrite::Set(_)) {
                if in_schema {
                    let provider = provider_of(document, account, preset.id);
                    let base_url = base_url_of(document, account);
                    provider_edit::put_account(
                        document,
                        account,
                        &AccountPatch {
                            provider: &provider,
                            base_url: base_url.as_deref(),
                            api_key: key,
                            headers: None,
                            display_name: Edit::Keep,
                        },
                    )
                    .map_err(written)?;
                } else {
                    // A legacy entry keeps its key where its endpoint is: a new
                    // `[provider_accounts]` table beside it would take over the
                    // id and point every model on it at the preset's endpoint.
                    provider_edit::patch_legacy_provider(document, account, None, None, key)
                        .map_err(written)?;
                }
            }
            let planned = plan_models(document, account, wire, models, true)?;
            write_planned(document, account, &planned).map_err(written)?;
            made = planned.into_iter().map(|p| p.id).collect();
            Ok(())
        })?;
        Ok(made)
    }

    pub fn edit_model(&self, id: &str, edit: &ModelEdit<'_>) -> Result<(), BookError> {
        self.write(|document, config| {
            if config.selection_is_codingplan_managed(id) {
                return Err(BookError::ManagedModelEdit(id.to_string()));
            }
            let legacy = !config.models.contains_key(id);
            let logical = config.logical_models();
            let Some(existing) = logical.get(id) else {
                return Err(BookError::NotFound(id.to_string()));
            };
            let model = edit.model.unwrap_or(&existing.model).trim();
            if model.is_empty() {
                return Err(BookError::ModelNameEmpty);
            }
            if legacy && matches!(edit.display_name, Edit::Set(_)) {
                return Err(BookError::LegacyNoDisplayName(id.to_string()));
            }
            let patch = ModelPatch {
                // The account a model hangs off is not something a model edit
                // moves.
                account: &existing.account,
                model,
                context_window: edit.window.unwrap_or(existing.context_window),
                supports_vision: edit.vision,
                reasoning_effort: edit.effort,
                reasoning_effort_levels: edit.levels,
                display_name: edit.display_name,
                max_tokens: edit.max_tokens,
                reasoning_history: edit.reasoning_history,
            };
            match legacy {
                true => provider_edit::patch_legacy_model(document, id, &patch),
                false => provider_edit::put_model(document, id, &patch),
            }
            .map_err(written)?;
            if edit.default {
                provider_edit::set_default_model(document, Some(id));
            }
            Ok(())
        })
        .map(|_| ())
    }

    pub fn delete_model(&self, id: &str) -> Result<(), BookError> {
        self.write(|document, config| {
            if config.selection_is_codingplan_managed(id) {
                return Err(BookError::ManagedModelDelete(id.to_string()));
            }
            if !config.models.contains_key(id) && !config.providers.contains_key(id) {
                return Err(BookError::NotFound(id.to_string()));
            }
            provider_edit::remove_model(document, id);
            provider_edit::remove_legacy_provider(document, id);
            self.drop_dangling_default(document)
        })
        .map(|_| ())
    }

    /// Point new sessions at `id`.
    pub fn set_default(&self, id: &str) -> Result<(), BookError> {
        self.write(|document, config| {
            if config.resolve_model(Some(id)).is_err() {
                return Err(BookError::NotFound(id.to_string()));
            }
            provider_edit::set_default_model(document, Some(id));
            Ok(())
        })
        .map(|_| ())
    }

    /// Take a default that no longer resolves out of the document, in the write
    /// that made it dangle.
    ///
    /// Asked of the document after the change rather than predicted before it:
    /// whether a selection still resolves is a question about the configuration
    /// as a whole.
    fn drop_dangling_default(
        &self,
        document: &mut toml_edit::DocumentMut,
    ) -> Result<(), BookError> {
        let (config, _) = Config::parse_disk_content_tolerant(&document.to_string(), &self.path)
            .map_err(written)?;
        let gone = |id: &str| config.resolve_model(Some(id)).is_err();
        if config.default_model.as_deref().is_some_and(gone) {
            provider_edit::set_default_model(document, None);
        }
        if !config.default_provider.is_empty() && gone(&config.default_provider) {
            provider_edit::clear_default_provider(document);
        }
        Ok(())
    }
}

/// The preset an edit moves an account onto, or `None` when what is stored
/// already speaks the protocol asked for (or none was).
fn moved_to(stored: &str, asked: Option<&str>) -> Option<&'static provider_preset::ProviderPreset> {
    let wanted = provider_preset::preset_or_compatible(asked?);
    let speaks = provider_preset::preset_or_compatible(stored).provider_type;
    (speaks != wanted.provider_type).then_some(wanted)
}

/// A protocol with no credential of its own drops a key left over from the one
/// before it: a local Ollama carrying an OpenAI key is a file holding a secret
/// nothing will ever send.
fn key_after_move<'a>(
    key: KeyWrite<'a>,
    moved: Option<&provider_preset::ProviderPreset>,
) -> KeyWrite<'a> {
    match moved {
        Some(preset) if matches!(preset.auth_kind, AuthKind::None) => KeyWrite::Clear,
        _ => key,
    }
}

/// What to call an account on a screen.
///
/// Its own `display_name` first, then the id — never the preset's name for a
/// custom account, or two accounts a person made on one vendor would be drawn
/// with one label and become indistinguishable.
pub fn account_label(config: &Config, id: &str) -> String {
    if let Some(account) = config.provider_accounts.get(id) {
        if let Some(name) = account
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            return name.to_string();
        }
        if account.provider != id {
            return id.to_string();
        }
    }
    provider_preset::preset(id)
        .map(|preset| preset.display_name.to_string())
        .unwrap_or_else(|| id.to_string())
}

/// One model about to be written, decided against the file as it was read.
struct Planned {
    id: String,
    model: String,
    display_name: Option<String>,
    window: usize,
    max_tokens: Option<usize>,
    vision: Option<bool>,
    effort: Option<String>,
    levels: Option<Vec<String>>,
    default: bool,
}

/// Ids and settings for `models` under `account`, decided against the document
/// under the lock: each id free of the file *and* of the ones planned before it
/// — two models of one batch must not be given the same id.
fn plan_models(
    document: &toml_edit::DocumentMut,
    account: &str,
    wire: &str,
    models: &[ModelInput<'_>],
    reject_existing: bool,
) -> Result<Vec<Planned>, BookError> {
    let mut taken = table_keys(document, "models");
    taken.extend(table_keys(document, "providers"));
    let mut names = if reject_existing {
        models_of(document, account)
    } else {
        Vec::new()
    };
    let mut planned = Vec::with_capacity(models.len());
    for input in models {
        let model = input.model.trim().to_string();
        if reject_existing {
            if names.iter().any(|n| n == &model) {
                return Err(BookError::ModelExists(model));
            }
            names.push(model.clone());
        }
        let id = match input.id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(chosen) => {
                if taken.iter().any(|t| t == chosen) {
                    return Err(BookError::IdTaken(chosen.to_string()));
                }
                chosen.to_string()
            }
            None => free_id(&format!("{account}/{model}"), |candidate| {
                taken.iter().any(|t| t == candidate)
            }),
        };
        taken.push(id.clone());
        planned.push(Planned {
            id,
            model,
            display_name: input
                .display_name
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string),
            window: input
                .window
                .unwrap_or_else(|| default_context_window_for(wire)),
            max_tokens: input.max_tokens,
            vision: input.vision,
            effort: input.effort.map(str::to_string),
            levels: input.levels.map(<[String]>::to_vec),
            default: input.default,
        });
    }
    Ok(planned)
}

/// The keys of `[<parent>.*]` as the document holds them now.
fn table_keys(document: &toml_edit::DocumentMut, parent: &str) -> Vec<String> {
    document
        .get(parent)
        .and_then(|item| item.as_table_like())
        .map(|table| table.iter().map(|(key, _)| key.to_string()).collect())
        .unwrap_or_default()
}

/// The model names `account` already has in the document.
fn models_of(document: &toml_edit::DocumentMut, account: &str) -> Vec<String> {
    document
        .get("models")
        .and_then(|item| item.as_table_like())
        .map(|table| {
            table
                .iter()
                .filter(|(_, item)| item.get("account").and_then(|a| a.as_str()) == Some(account))
                .filter_map(|(_, item)| {
                    item.get("model")
                        .and_then(|m| m.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A patch that failed in the document writer.
fn written(error: anyhow::Error) -> BookError {
    BookError::Write(format!("{error:#}"))
}

/// The id a name becomes before it is checked against the file: sanitised,
/// and kept out of the gateway's namespace, where it would be taken for a
/// managed account — undeletable, and never asked for a key.
fn base_id(name: &str) -> Result<String, BookError> {
    let base = sanitize(name);
    if base.is_empty() {
        return Err(BookError::NameRules);
    }
    Ok(match is_codingplan_provider_name(&base) {
        true => format!("custom-{base}"),
        false => base,
    })
}

/// The id an account with this name would get.
///
/// The same rule `create_account` applies, so a caller that needs to refer
/// to an account before it exists (a migration report, say) names it the
/// way it will be written.
///
/// An error when the name cannot become an account at all.
pub fn account_id_for(name: &str) -> Result<String, BookError> {
    base_id(name)
}

fn write_planned(
    document: &mut toml_edit::DocumentMut,
    account: &str,
    planned: &[Planned],
) -> anyhow::Result<()> {
    for model in planned {
        provider_edit::put_model(
            document,
            &model.id,
            &ModelPatch {
                account,
                model: &model.model,
                context_window: model.window,
                supports_vision: Edit::from_option(model.vision),
                reasoning_effort: Edit::from_option(model.effort.as_deref()),
                reasoning_effort_levels: Edit::from_option(model.levels.as_deref()),
                // New: nothing to keep, so unset means "not written".
                display_name: match model.display_name.as_deref() {
                    Some(name) => Edit::Set(name),
                    None => Edit::Keep,
                },
                max_tokens: match model.max_tokens {
                    Some(n) => Edit::Set(n),
                    None => Edit::Keep,
                },
                reasoning_history: Edit::Keep,
            },
        )?;
        if model.default {
            provider_edit::set_default_model(document, Some(&model.id));
        }
    }
    Ok(())
}

/// What a typed key field means for the file.
///
/// Empty is **keep**, not clear: the stored credential is never read back into
/// a form, so there is nothing to prefill the field with — and a person who
/// opened a form to change an endpoint has not asked for their key to be thrown
/// away.
fn written_key(typed: Option<&str>) -> KeyWrite<'_> {
    match typed.map(str::trim).filter(|key| !key.is_empty()) {
        Some(key) => KeyWrite::Set(key),
        None => KeyWrite::Keep,
    }
}

/// An id a TOML table can be keyed by, from whatever a person typed.
pub fn sanitize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// `base`, or the first `base-N` nobody has taken.
fn free_id(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| base.to_string())
}

/// The endpoint worth storing: `None` when it is the protocol's own default,
/// which keeps a file from pinning a URL that should follow the build.
fn endpoint_override<'a>(endpoint: &'a str, preset_id: &str) -> Option<&'a str> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return None;
    }
    let default = provider_preset::preset(preset_id).and_then(|p| p.default_base_url);
    (Some(endpoint) != default).then_some(endpoint)
}

/// The endpoint worth storing for this protocol.
///
/// `None` when the endpoint is empty or is the protocol's own default — the
/// same rule `create_account` applies.
pub fn effective_endpoint(protocol: &str, endpoint: &str) -> Option<String> {
    endpoint_override(endpoint, protocol).map(str::to_string)
}

/// What an account already says it speaks, so setting a key does not also move
/// its protocol. Falls back to the preset the caller resolved.
fn provider_of(document: &toml_edit::DocumentMut, id: &str, fallback: &str) -> String {
    document
        .get("provider_accounts")
        .and_then(|table| table.get(id))
        .and_then(|account| account.get("provider"))
        .and_then(|item| item.as_str())
        .unwrap_or(fallback)
        .to_string()
}

/// The endpoint an account already stores, so setting a key does not also take
/// it out.
fn base_url_of(document: &toml_edit::DocumentMut, id: &str) -> Option<String> {
    document
        .get("provider_accounts")
        .and_then(|table| table.get(id))
        .and_then(|account| account.get("base_url"))
        .and_then(|item| item.as_str())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_survive_resolution_and_atomic_keep_replace_clear_edits() {
        let (book, path) = book("headers", HAND);
        let initial: crate::provider_headers::HeaderChanges =
            serde_json::from_str(r#"{"X-Token":"secret","Version":"v1"}"#).unwrap();
        let edit = |headers| AccountEdit {
            protocol: Some("openai-compatible"),
            endpoint: Some("https://one.example.com/v1"),
            headers,
            ..Default::default()
        };
        book.edit_account("mine", &edit(Some(&initial))).unwrap();
        let resolved = book.load().resolve_model(Some("mine/a")).unwrap();
        assert_eq!(resolved.headers.names(), vec!["version", "x-token"]);
        assert_eq!(resolved.to_provider_config().headers, resolved.headers);
        book.edit_account("mine", &edit(None)).unwrap();
        assert!(text(&path).contains("secret"));
        let keep: crate::provider_headers::HeaderChanges =
            serde_json::from_str(r#"{"x-token":null}"#).unwrap();
        book.edit_account("mine", &edit(Some(&keep))).unwrap();
        let saved = book.load();
        let h = &saved.provider_accounts["mine"].headers;
        assert_eq!(h.names(), vec!["x-token"]);
        assert_eq!(h.iter().next(), Some(("x-token", "secret")));
        let missing: crate::provider_headers::HeaderChanges =
            serde_json::from_str(r#"{"unknown":null}"#).unwrap();
        let before = text(&path);
        assert!(book.edit_account("mine", &edit(Some(&missing))).is_err());
        assert_eq!(
            text(&path),
            before,
            "a rejected edit must not touch the file"
        );
        book.edit_account("mine", &edit(Some(&Default::default())))
            .unwrap();
        assert!(book.load().provider_accounts["mine"].headers.is_empty());
        assert!(!text(&path).contains("headers"));
    }

    const HAND: &str = r#"# my providers, by hand
default_model = "mine/a"

[provider_accounts.mine]
provider = "openai-compatible"
base_url = "https://one.example.com/v1"
api_key = "sk-one"

[models."mine/a"]
# tuned by hand
account = "mine"
model = "a"
context_window = 128000
max_tokens = 4096
reasoning_effort_levels = ["low", "high"]
"#;

    fn book(name: &str, text: &str) -> (ProviderBook, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "atomcode-book-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, text).unwrap();
        (ProviderBook::new(path.clone()), path)
    }

    fn text(path: &PathBuf) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn model<'a>(name: &'a str) -> ModelInput<'a> {
        ModelInput {
            model: name,
            ..Default::default()
        }
    }

    /// The web page's one-pass form: a vendor, a key and two models land in one
    /// write — the preset id kept as the account's `provider`, the models named
    /// after the account, the default moved, and the person's comments intact.
    #[test]
    fn an_account_and_its_models_are_written_together() {
        let (book, path) = book("create", HAND);
        let (id, models) = book
            .create_account(
                &AccountInput {
                    headers: None,
                    name: "deepseek",
                    protocol: "deepseek",
                    display_name: Some("我的 DeepSeek"),
                    endpoint: "",
                    key: Some("sk-ds"),
                    exact_id: false,
                },
                &[
                    ModelInput {
                        display_name: Some("V4 Flash"),
                        window: Some(1_000_000),
                        max_tokens: Some(32_000),
                        vision: Some(false),
                        default: true,
                        ..model("deepseek-v4-flash")
                    },
                    model("deepseek-v4-pro"),
                ],
            )
            .unwrap();
        assert_eq!(id, "deepseek");
        assert_eq!(
            models,
            vec!["deepseek/deepseek-v4-flash", "deepseek/deepseek-v4-pro"]
        );
        let config = book.load();
        let account = &config.provider_accounts["deepseek"];
        assert_eq!(account.provider, "deepseek", "the vendor, not its wire");
        assert_eq!(
            account.base_url, None,
            "the preset's endpoint is not pinned"
        );
        assert_eq!(account.display_name.as_deref(), Some("我的 DeepSeek"));
        let flash = &config.models["deepseek/deepseek-v4-flash"];
        assert_eq!(flash.display_name.as_deref(), Some("V4 Flash"));
        assert_eq!(flash.context_window, 1_000_000);
        assert_eq!(flash.max_tokens, Some(32_000));
        assert_eq!(
            config.default_model.as_deref(),
            Some("deepseek/deepseek-v4-flash")
        );
        let written = text(&path);
        assert!(written.starts_with("# my providers, by hand"), "{written}");
        assert!(written.contains("# tuned by hand"), "{written}");
    }

    /// A custom protocol has no endpoint of its own; the form is refused and
    /// nothing is written — not an account with no models, not anything.
    #[test]
    fn a_custom_account_with_no_endpoint_writes_nothing() {
        let (book, path) = book("no-endpoint", HAND);
        let before = text(&path);
        let refused = book.create_account(
            &AccountInput {
                name: "gw",
                protocol: "openai-compatible",
                endpoint: " ",
                ..Default::default()
            },
            &[model("m")],
        );
        assert_eq!(refused, Err(BookError::ProtocolNeedsEndpoint));
        let empty = book.create_account(
            &AccountInput {
                name: "gw",
                protocol: "openai-compatible",
                endpoint: "https://gw.example/v1",
                ..Default::default()
            },
            &[model(" ")],
        );
        assert_eq!(empty, Err(BookError::ModelNameEmpty));
        assert_eq!(text(&path), before);
    }

    /// Two models of one batch never share an id, even when one chose the id the
    /// other would have been given.
    #[test]
    fn one_batch_never_gives_two_models_one_id() {
        let (book, _) = book("batch-ids", HAND);
        let chosen = ModelInput {
            id: Some("mine/b"),
            ..model("x")
        };
        let ids = book.add_models("mine", &[chosen, model("b")]).unwrap();
        assert_eq!(ids, vec!["mine/b", "mine/b-2"]);
        assert_eq!(book.load().models.len(), 3);
    }

    /// An edit from a form that does not show a field leaves it alone: the web
    /// page edits a name and a window, and the hand-written output cap and
    /// effort levels survive it.
    #[test]
    fn a_model_edit_keeps_what_it_was_not_given() {
        let (book, path) = book("keep", HAND);
        book.edit_model(
            "mine/a",
            &ModelEdit {
                model: Some("a"),
                window: Some(256_000),
                display_name: Edit::Set("Model A"),
                ..Default::default()
            },
        )
        .unwrap();
        let config = book.load();
        let a = &config.models["mine/a"];
        assert_eq!(a.context_window, 256_000);
        assert_eq!(a.display_name.as_deref(), Some("Model A"));
        assert_eq!(a.max_tokens, Some(4096));
        assert_eq!(
            a.reasoning_effort_levels.as_deref(),
            Some(&["low".to_string(), "high".to_string()][..])
        );
        assert!(text(&path).contains("# tuned by hand"));

        book.edit_model(
            "mine/a",
            &ModelEdit {
                model: Some("a"),
                display_name: Edit::Clear,
                max_tokens: Edit::Clear,
                ..Default::default()
            },
        )
        .unwrap();
        let a = &book.load().models["mine/a"];
        assert_eq!(a.display_name, None);
        assert_eq!(a.max_tokens, None);
        assert_eq!(a.context_window, 256_000, "an unset window is kept");
    }

    /// A key typed beside a new model goes on the account — and only the key:
    /// the account's own endpoint stays where it was.
    #[test]
    fn a_key_given_with_a_model_leaves_the_accounts_endpoint() {
        let (book, _) = book("key-endpoint", HAND);
        book.add_model(&ModelInput {
            account: "mine",
            key: Some("sk-new"),
            ..model("c")
        })
        .unwrap();
        let account = &book.load().provider_accounts["mine"];
        assert_eq!(account.api_key.as_deref(), Some("sk-new"));
        assert_eq!(
            account.base_url.as_deref(),
            Some("https://one.example.com/v1")
        );
    }

    /// An account's name can be set and cleared without moving its vendor.
    #[test]
    fn an_account_edit_names_it_without_moving_its_vendor() {
        let (book, _) = book("rename", HAND);
        book.create_account(
            &AccountInput {
                name: "deepseek",
                protocol: "deepseek",
                key: Some("sk"),
                ..Default::default()
            },
            &[model("deepseek-v4-flash")],
        )
        .unwrap();
        book.edit_account(
            "deepseek",
            &AccountEdit {
                // The page sends the wire it shows; same wire, same vendor.
                protocol: Some("openai-compatible"),
                endpoint: Some("https://api.deepseek.com/v1"),
                display_name: Edit::Set("公司账号"),
                ..Default::default()
            },
        )
        .unwrap();
        let account = &book.load().provider_accounts["deepseek"];
        assert_eq!(account.provider, "deepseek");
        assert_eq!(account.display_name.as_deref(), Some("公司账号"));
        assert_eq!(account.api_key.as_deref(), Some("sk"), "an empty key keeps");
    }

    /// Deleting an account takes its models and the default that pointed at
    /// one of them.
    #[test]
    fn deleting_an_account_takes_its_models_and_their_default() {
        let (book, _) = book("delete", HAND);
        book.delete_account("mine").unwrap();
        let config = book.load();
        assert!(config.provider_accounts.is_empty());
        assert!(config.models.is_empty());
        assert_eq!(config.default_model, None);
    }

    #[test]
    fn a_default_that_does_not_resolve_is_refused() {
        let (book, _) = book("default", HAND);
        assert_eq!(
            book.set_default("nobody/here"),
            Err(BookError::NotFound("nobody/here".into()))
        );
        book.add_model(&model("b")).ok();
        book.add_models("mine", &[model("b")]).unwrap();
        book.set_default("mine/b").unwrap();
        assert_eq!(book.load().default_model.as_deref(), Some("mine/b"));
    }

    /// A chosen id that is taken — in any case — is refused, not suffixed; a
    /// chosen selection id is kept as given, and refused when taken.
    #[test]
    fn a_chosen_id_is_kept_or_refused_never_suffixed() {
        let (book, path) = book("chosen", HAND);
        let before = text(&path);
        let custom = |name: &'static str| AccountInput {
            name,
            protocol: "openai-compatible",
            endpoint: "https://gw.example/v1",
            exact_id: true,
            ..Default::default()
        };
        assert_eq!(
            book.create_account(&custom("MINE"), &[model("m")]),
            Err(BookError::IdTaken("MINE".into()))
        );
        assert_eq!(text(&path), before, "a refusal writes nothing");
        let (id, models) = book
            .create_account(
                &custom("gw"),
                &[ModelInput {
                    id: Some("fast"),
                    ..model("m")
                }],
            )
            .unwrap();
        assert_eq!((id.as_str(), models), ("gw", vec!["fast".to_string()]));
        assert_eq!(
            book.add_models(
                "gw",
                &[ModelInput {
                    id: Some("fast"),
                    ..model("n")
                }]
            ),
            Err(BookError::IdTaken("fast".into()))
        );
    }

    /// Asked to, the book refuses a model the account already has, or one
    /// named twice in a batch — and writes none of the batch.
    #[test]
    fn an_existing_model_is_refused_when_asked() {
        let (book, path) = book("exists", HAND);
        let before = text(&path);
        assert_eq!(
            book.add_models("mine", &[model("c"), model("a")]),
            Err(BookError::ModelExists("a".into()))
        );
        assert_eq!(
            book.add_models("mine", &[model("c"), model("c")]),
            Err(BookError::ModelExists("c".into()))
        );
        assert_eq!(text(&path), before);
    }

    /// A key typed beside a model for a legacy entry goes into that entry: a
    /// new account table of the same name would take the id over and point
    /// every model on it somewhere else.
    #[test]
    fn a_key_for_a_legacy_entry_stays_in_it() {
        let legacy = "[providers.vllm]\ntype = \"openai\"\nmodel = \"q\"\nbase_url = \"http://10.0.0.5:8000/v1\"\n";
        let (book, _) = book("legacy-key", legacy);
        book.add_model(&ModelInput {
            account: "vllm",
            key: Some("sk-local"),
            ..model("q2")
        })
        .unwrap();
        let config = book.load();
        assert!(!config.provider_accounts.contains_key("vllm"));
        assert_eq!(
            config.providers["vllm"].api_key.as_deref(),
            Some("sk-local")
        );
        assert_eq!(
            config.providers["vllm"].base_url.as_deref(),
            Some("http://10.0.0.5:8000/v1")
        );
    }

    /// Moving an account onto a protocol with no endpoint of its own, with none
    /// stored, would leave every model on it unresolvable: refused.
    #[test]
    fn a_protocol_move_without_an_endpoint_is_refused() {
        let local = "[provider_accounts.local]\nprovider = \"ollama\"\n";
        let (book, _) = book("move", local);
        assert_eq!(
            book.edit_account(
                "local",
                &AccountEdit {
                    protocol: Some("anthropic-compatible"),
                    endpoint: Some(""),
                    ..Default::default()
                }
            ),
            Err(BookError::ProtocolNeedsEndpoint)
        );
        assert_eq!(book.load().provider_accounts["local"].provider, "ollama");
    }

    /// A legacy entry has no display name to set; clearing one is no change.
    #[test]
    fn a_legacy_entry_takes_no_display_name() {
        let legacy = "[providers.old]\ntype = \"openai\"\nmodel = \"m\"\nbase_url = \"https://x.example/v1\"\n";
        let (book, _) = book("legacy-name", legacy);
        assert_eq!(
            book.edit_model(
                "old",
                &ModelEdit {
                    model: Some("m"),
                    display_name: Edit::Set("Old"),
                    ..Default::default()
                }
            ),
            Err(BookError::LegacyNoDisplayName("old".into()))
        );
        book.edit_model(
            "old",
            &ModelEdit {
                model: Some("m"),
                display_name: Edit::Clear,
                reasoning_history: Edit::Set("exclude"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            book.load().providers["old"].reasoning_history.as_deref(),
            Some("exclude")
        );
    }

    const INLINE: &str = r#"provider_accounts = { a = { provider = "openai-compatible", base_url = "https://a.example/v1", api_key = "sk-a", user_agent = "mine" }, b = { provider = "openai-compatible", base_url = "https://b.example/v1", api_key = "sk-b" } }
models = { "a/m" = { account = "a", model = "m", context_window = 1000, max_tokens = 77 } }
"#;

    /// An inline table is the same configuration as a headed one. Every change
    /// made to it used to throw the rest of it away, keys included, or do
    /// nothing, and report success either way.
    #[test]
    fn inline_tables_are_edited_in_place() {
        let (book, path) = book("inline", INLINE);
        let (id, _) = book
            .create_imported_account(
                &AccountInput {
                    name: "c",
                    protocol: "openai-compatible",
                    endpoint: "https://c.example/v1",
                    key: Some("sk-c"),
                    ..Default::default()
                },
                &[model("n")],
            )
            .unwrap();
        assert_eq!(id, "c");
        let headers: crate::provider_headers::HeaderChanges =
            serde_json::from_str(r#"{"x-token":"t"}"#).unwrap();
        book.edit_account(
            "a",
            &AccountEdit {
                endpoint: Some("https://a2.example/v1"),
                headers: Some(&headers),
                ..Default::default()
            },
        )
        .unwrap();
        book.edit_model(
            "a/m",
            &ModelEdit {
                window: Some(2000),
                default: true,
                ..Default::default()
            },
        )
        .unwrap();

        let config = book.load();
        let key = |id: &str| config.provider_accounts[id].api_key.clone();
        assert_eq!(key("a").as_deref(), Some("sk-a"));
        assert_eq!(key("b").as_deref(), Some("sk-b"));
        assert_eq!(key("c").as_deref(), Some("sk-c"));
        assert!(config.provider_accounts["c"].disable_api_key_fallback);
        let a = &config.provider_accounts["a"];
        assert_eq!(a.base_url.as_deref(), Some("https://a2.example/v1"));
        assert_eq!(a.headers.names(), vec!["x-token"]);
        assert!(text(&path).contains(r#"user_agent = "mine""#));
        assert_eq!(config.models["a/m"].context_window, 2000);
        assert_eq!(config.models["a/m"].max_tokens, Some(77));
        assert_eq!(config.models["c/n"].account, "c");

        book.delete_account("a").unwrap();
        let config = book.load();
        assert!(!config.provider_accounts.contains_key("a"));
        assert!(!config.models.contains_key("a/m"));
        assert_eq!(config.default_model, None, "it pointed at a model now gone");
        assert!(config.provider_accounts.contains_key("b"));
        assert!(config.models.contains_key("c/n"));
    }

    /// The same, for one inline row under a headed parent and for a legacy one.
    #[test]
    fn an_inline_row_keeps_what_an_edit_did_not_name() {
        let source = r#"[provider_accounts]
a = { provider = "openai-compatible", base_url = "https://a.example/v1", api_key = "sk-a" }

[providers]
old = { type = "openai", model = "m", base_url = "https://old.example/v1", api_key = "sk-old" }
"#;
        let (book, _) = book("inline-row", source);
        for id in ["a", "old"] {
            book.edit_account(
                id,
                &AccountEdit {
                    endpoint: Some("https://new.example/v1"),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let config = book.load();
        let account = &config.provider_accounts["a"];
        assert_eq!(account.api_key.as_deref(), Some("sk-a"));
        assert_eq!(account.base_url.as_deref(), Some("https://new.example/v1"));
        let old = &config.providers["old"];
        assert_eq!(old.api_key.as_deref(), Some("sk-old"));
        assert_eq!(old.base_url.as_deref(), Some("https://new.example/v1"));
        book.delete_model("old").unwrap();
        assert!(book.load().providers.is_empty());
    }

    /// An edit racing a delete either lands first and is deleted, or finds
    /// nothing. Decided before the lock, it wrote the account back.
    #[test]
    fn an_edit_never_brings_back_what_a_delete_took() {
        let (book, path) = book("race", HAND);
        for _ in 0..40 {
            std::fs::write(&path, HAND).unwrap();
            let start = std::sync::Barrier::new(3);
            let (edited, moved) = std::thread::scope(|scope| {
                let account = scope.spawn(|| {
                    start.wait();
                    book.edit_account(
                        "mine",
                        &AccountEdit {
                            endpoint: Some("https://two.example.com/v1"),
                            ..Default::default()
                        },
                    )
                });
                let model = scope.spawn(|| {
                    start.wait();
                    book.edit_model(
                        "mine/a",
                        &ModelEdit {
                            window: Some(9),
                            default: true,
                            ..Default::default()
                        },
                    )
                });
                start.wait();
                book.delete_account("mine").unwrap();
                (account.join().unwrap(), model.join().unwrap())
            });
            for (outcome, id) in [(edited, "mine"), (moved, "mine/a")] {
                assert!(
                    outcome == Ok(()) || outcome == Err(BookError::NotFound(id.into())),
                    "{outcome:?}"
                );
            }
            let config = book.load();
            assert!(config.provider_accounts.is_empty(), "{}", text(&path));
            assert!(config.models.is_empty(), "{}", text(&path));
            assert_eq!(config.default_model, None);
        }
    }

    /// Left out, the protocol, endpoint and model name are the ones stored.
    #[test]
    fn an_edit_keeps_the_connection_it_was_not_given() {
        let (book, _) = book("keep", HAND);
        book.edit_account(
            "mine",
            &AccountEdit {
                key: Some("sk-two"),
                ..Default::default()
            },
        )
        .unwrap();
        book.edit_model("mine/a", &ModelEdit::default()).unwrap();
        let config = book.load();
        let account = &config.provider_accounts["mine"];
        assert_eq!(account.provider, "openai-compatible");
        assert_eq!(
            account.base_url.as_deref(),
            Some("https://one.example.com/v1")
        );
        assert_eq!(account.api_key.as_deref(), Some("sk-two"));
        assert_eq!(config.models["mine/a"].model, "a");
    }

    /// A legacy entry moved onto a protocol with no credential gives its old
    /// key up, as an account does.
    #[test]
    fn a_legacy_entry_moved_to_a_keyless_protocol_drops_its_key() {
        let legacy = "[providers.old]\ntype = \"openai\"\nmodel = \"m\"\nbase_url = \"https://x.example/v1\"\napi_key = \"sk-old\"\n";
        let (book, path) = book("legacy-keyless", legacy);
        book.edit_account(
            "old",
            &AccountEdit {
                protocol: Some("ollama"),
                endpoint: Some("http://localhost:11434"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(book.load().providers["old"].provider_type, "ollama");
        assert!(!text(&path).contains("api_key"), "{}", text(&path));
    }

    /// One model added on its own is held to the same rule as a batch.
    #[test]
    fn a_model_added_twice_is_refused() {
        let (book, path) = book("twice", HAND);
        let again = ModelInput {
            account: "mine",
            ..model("a")
        };
        assert_eq!(
            book.add_model(&again),
            Err(BookError::ModelExists("a".into()))
        );
        assert_eq!(text(&path), HAND);
    }
}
