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
    /// A header change is malformed (a name or value that cannot be sent).
    InvalidHeader(String),
}

impl std::fmt::Display for BookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BookError::NameRules => write!(f, "the name has nothing an id can be made from"),
            BookError::ProtocolNeedsEndpoint => write!(f, "this protocol needs an endpoint"),
            BookError::ModelNameEmpty => write!(f, "the model name is empty"),
            BookError::ManagedAccountEdit(id) => {
                write!(f, "'{id}' is managed by /login and cannot be edited")
            }
            BookError::ManagedAccountDelete(id) => {
                write!(f, "'{id}' is managed by /login and cannot be deleted")
            }
            BookError::ManagedAccountModels(id) => {
                write!(f, "'{id}' is managed by /login; its models are not yours")
            }
            BookError::ManagedModelEdit(id) => {
                write!(f, "'{id}' is managed by /login and cannot be edited")
            }
            BookError::ManagedModelDelete(id) => {
                write!(f, "'{id}' is managed by /login and cannot be deleted")
            }
            BookError::NotFound(id) => write!(f, "'{id}' is not in the configuration"),
            BookError::IdTaken(id) => write!(f, "'{id}' is already in the configuration"),
            BookError::ModelExists(model) => write!(f, "'{model}' is already under this account"),
            BookError::LegacyNoDisplayName(id) => {
                write!(f, "'{id}' is a legacy entry and has no display name")
            }
            BookError::Write(why) => write!(f, "the configuration could not be written: {why}"),
            BookError::InvalidHeader(why) => write!(f, "invalid HTTP header: {why}"),
        }
    }
}

impl std::error::Error for BookError {}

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
    pub protocol: &'a str,
    pub endpoint: &'a str,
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
    pub model: &'a str,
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

    /// One patch whose decisions are made **inside** the lock, against the
    /// configuration as it is then. An id picked from a read taken before the
    /// lock is an id a concurrent write may already have taken, and the second
    /// writer would patch over the first. The typed snapshot the lock itself
    /// read is handed to the closure, so classifying against it and patching
    /// the document cannot disagree.
    ///
    /// The refusal travels back by value through the `anyhow` channel and is
    /// downcast: the lock runs the closure once, but nothing here relies on
    /// that, and a non-[`BookError`] failure keeps its own message instead of
    /// being flattened into a placeholder.
    fn write_deciding<F>(&self, mutate: F) -> Result<Config, BookError>
    where
        F: FnOnce(&mut toml_edit::DocumentMut, &Config) -> Result<(), BookError>,
    {
        let result = ConfigStore::new(self.path.clone()).update_document_with_snapshot(
            |document, snapshot| {
                let config = snapshot
                    .map(|snapshot| snapshot.config.clone())
                    .unwrap_or_default();
                mutate(document, &config).map_err(anyhow::Error::new)
            },
        );
        match result {
            Ok(commit) => Ok(commit.snapshot.config),
            Err(error) => Err(error
                .downcast::<BookError>()
                .unwrap_or_else(|error| BookError::Write(format!("{error:#}")))),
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
        if let Some(headers) = input.headers {
            headers
                .validate()
                .map_err(|why| BookError::InvalidHeader(why.to_string()))?;
        }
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
        self.write_deciding(|document, _config| {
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
        if let Some(headers) = edit.headers {
            headers
                .validate()
                .map_err(|why| BookError::InvalidHeader(why.to_string()))?;
        }
        let wanted = provider_preset::preset_or_compatible(edit.protocol);
        let key = written_key(edit.key);
        let endpoint = edit.endpoint.trim();
        let id = id.to_string();
        self.write_deciding(|document, config| {
            if config.account_is_codingplan_managed(&id) {
                return Err(BookError::ManagedAccountEdit(id.clone()));
            }
            let legacy =
                !config.provider_accounts.contains_key(&id) && config.providers.contains_key(&id);
            if !legacy && !config.provider_accounts.contains_key(&id) {
                return Err(BookError::NotFound(id.clone()));
            }
            let stored = if legacy {
                config
                    .providers
                    .get(&id)
                    .map(|p| p.provider_type.clone())
                    .unwrap_or_default()
            } else {
                config
                    .provider_accounts
                    .get(&id)
                    .map(|a| a.provider.clone())
                    .unwrap_or_else(|| id.clone())
            };
            // A stored account may name a vendor preset (`deepseek`) that speaks
            // the protocol asked for. Leaving the protocol where it was must not
            // rewrite `deepseek` into `openai-compatible`, so the wire is
            // compared rather than the id.
            let moved = provider_preset::preset_or_compatible(&stored).provider_type
                != wanted.provider_type;
            if legacy {
                if matches!(edit.display_name, Edit::Set(_)) {
                    return Err(BookError::LegacyNoDisplayName(id.clone()));
                }
                let wire = moved.then(|| wanted.provider_type.wire());
                let endpoint = (!endpoint.is_empty()).then_some(endpoint);
                provider_edit::patch_legacy_provider(document, &id, wire, endpoint, key)
                    .map_err(written)?;
                provider_edit::put_headers(document, "providers", &id, edit.headers)
                    .map_err(written)?;
                return Ok(());
            }
            let provider = if moved { wanted.id.to_string() } else { stored };
            let endpoint = endpoint_override(endpoint, &provider).map(str::to_string);
            // A protocol with no endpoint of its own, and none stored: every
            // model on the account would stop resolving.
            if endpoint.is_none()
                && provider_preset::preset_or_compatible(&provider)
                    .default_base_url
                    .is_none()
            {
                return Err(BookError::ProtocolNeedsEndpoint);
            }
            // A protocol with no credential of its own drops a key left over from
            // the one before it: a local Ollama carrying an OpenAI key is a file
            // holding a secret nothing will ever send.
            let clears = moved && matches!(wanted.auth_kind, AuthKind::None);
            provider_edit::put_account(
                document,
                &id,
                &AccountPatch {
                    provider: &provider,
                    base_url: endpoint.as_deref(),
                    api_key: if clears { KeyWrite::Clear } else { key },
                    headers: edit.headers,
                    display_name: edit.display_name,
                },
            )
            .map_err(written)?;
            Ok(())
        })?;
        Ok(())
    }

    /// An account and every model under it. A model profile pointing at an
    /// account that is gone is a selection that cannot resolve.
    pub fn delete_account(&self, id: &str) -> Result<(), BookError> {
        let id = id.to_string();
        self.write_deciding(|document, config| {
            if config.account_is_codingplan_managed(&id) {
                return Err(BookError::ManagedAccountDelete(id.clone()));
            }
            if !config.provider_accounts.contains_key(&id) && !config.providers.contains_key(&id) {
                return Err(BookError::NotFound(id.clone()));
            }
            let orphans: Vec<String> = config
                .models
                .iter()
                .filter(|(_, model)| model.account == id)
                .map(|(model_id, _)| model_id.clone())
                .collect();
            provider_edit::remove_account(document, &id);
            provider_edit::remove_legacy_provider(document, &id);
            for model in &orphans {
                provider_edit::remove_model(document, model);
            }
            Ok(())
        })?;
        self.clear_dangling_default()
    }

    pub fn add_model(&self, input: &ModelInput<'_>) -> Result<String, BookError> {
        self.add_models(input.account, std::slice::from_ref(input), true)
            .map(|mut ids| ids.remove(0))
    }

    /// Several models under one account, in one write. `models[*].account` is
    /// ignored in favour of `account`.
    ///
    /// An offer — a preset id with no account in the file yet — becomes an
    /// account here: adding a model to it is the gesture that turns "this build
    /// knows about deepseek" into "you have one".
    ///
    /// `reject_existing` refuses a model the account already has (or one named
    /// twice in the batch) rather than adding a second row with a `-2` id.
    pub fn add_models(
        &self,
        account: &str,
        models: &[ModelInput<'_>],
        reject_existing: bool,
    ) -> Result<Vec<String>, BookError> {
        if models.is_empty() || models.iter().any(|m| m.model.trim().is_empty()) {
            return Err(BookError::ModelNameEmpty);
        }
        // A key typed beside a model is the account's; the first one wins.
        let key = written_key(models.iter().find_map(|m| m.key));
        let account = account.to_string();
        let mut made: Vec<String> = Vec::new();
        self.write_deciding(|document, config| {
            if config.account_is_codingplan_managed(&account) {
                return Err(BookError::ManagedAccountModels(account.clone()));
            }
            let preset_id = config
                .logical_accounts()
                .get(account.as_str())
                .map(|account| account.provider.clone())
                .unwrap_or_else(|| account.clone());
            let preset = provider_preset::preset_or_compatible(&preset_id);
            let wire = preset.provider_type.wire();
            let in_schema = table_keys(document, "provider_accounts")
                .iter()
                .any(|t| t == &account);
            let legacy = table_keys(document, "providers")
                .iter()
                .any(|t| t == &account);
            if !in_schema && !legacy {
                provider_edit::put_account(
                    document,
                    &account,
                    &AccountPatch {
                        provider: preset.id,
                        base_url: preset.default_base_url,
                        api_key: key,
                        headers: None,
                        display_name: Edit::Keep,
                    },
                )
                .map_err(written)?;
            } else if let KeyWrite::Set(typed) = key {
                if in_schema {
                    let provider = provider_of(document, &account, preset.id);
                    let base_url = base_url_of(document, &account);
                    provider_edit::put_account(
                        document,
                        &account,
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
                    provider_edit::patch_legacy_provider(
                        document,
                        &account,
                        None,
                        None,
                        KeyWrite::Set(typed),
                    )
                    .map_err(written)?;
                }
            }
            let planned = plan_models(document, &account, wire, models, reject_existing)?;
            write_planned(document, &account, &planned).map_err(written)?;
            made = planned.into_iter().map(|p| p.id).collect();
            Ok(())
        })?;
        Ok(made)
    }

    pub fn edit_model(&self, id: &str, edit: &ModelEdit<'_>) -> Result<(), BookError> {
        let model = edit.model.trim().to_string();
        if model.is_empty() {
            return Err(BookError::ModelNameEmpty);
        }
        let id = id.to_string();
        let default = edit.default;
        self.write_deciding(|document, config| {
            if config.selection_is_codingplan_managed(&id) {
                return Err(BookError::ManagedModelEdit(id.clone()));
            }
            let legacy = !config.models.contains_key(&id) && config.providers.contains_key(&id);
            if !legacy && !config.models.contains_key(&id) {
                return Err(BookError::NotFound(id.clone()));
            }
            if legacy && matches!(edit.display_name, Edit::Set(_)) {
                return Err(BookError::LegacyNoDisplayName(id.clone()));
            }
            let logical = config.logical_models();
            let existing = logical.get(&id);
            let window = edit
                .window
                .unwrap_or_else(|| existing.map(|m| m.context_window).unwrap_or(128_000));
            // The account a model hangs off is not something a model edit moves.
            let account = existing.map(|m| m.account.clone()).unwrap_or_default();
            let patch = ModelPatch {
                account: &account,
                model: &model,
                context_window: Edit::Set(window),
                supports_vision: edit.vision,
                reasoning_effort: edit.effort,
                reasoning_effort_levels: edit.levels,
                display_name: edit.display_name,
                max_tokens: edit.max_tokens,
                reasoning_history: edit.reasoning_history,
            };
            match legacy {
                true => {
                    provider_edit::patch_legacy_model(document, &id, &patch).map_err(written)?
                }
                false => provider_edit::put_model(document, &id, &patch).map_err(written)?,
            }
            if default {
                provider_edit::set_default_model(document, Some(&id));
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn delete_model(&self, id: &str) -> Result<(), BookError> {
        let id = id.to_string();
        self.write_deciding(|document, config| {
            if config.selection_is_codingplan_managed(&id) {
                return Err(BookError::ManagedModelDelete(id.clone()));
            }
            if !config.models.contains_key(&id) && !config.providers.contains_key(&id) {
                return Err(BookError::NotFound(id.clone()));
            }
            provider_edit::remove_model(document, &id);
            provider_edit::remove_legacy_provider(document, &id);
            Ok(())
        })?;
        self.clear_dangling_default()
    }

    /// Point new sessions at `id`.
    pub fn set_default(&self, id: &str) -> Result<(), BookError> {
        let id = id.to_string();
        self.write_deciding(|document, config| {
            if config.resolve_model(Some(&id)).is_err() {
                return Err(BookError::NotFound(id.clone()));
            }
            provider_edit::set_default_model(document, Some(&id));
            Ok(())
        })?;
        Ok(())
    }

    /// Take a default that no longer resolves out of the file.
    ///
    /// Asked against the configuration the lock holds now rather than the one a
    /// prior read saw: a default that has since started resolving again must be
    /// left alone, not cleared on a stale diagnosis.
    pub fn clear_dangling_default(&self) -> Result<(), BookError> {
        self.write_deciding(|document, config| {
            let stale_model = config
                .default_model
                .as_deref()
                .is_some_and(|id| config.resolve_model(Some(id)).is_err());
            let stale_legacy = !config.default_provider.is_empty()
                && config
                    .resolve_model(Some(config.default_provider.as_str()))
                    .is_err();
            if stale_model {
                provider_edit::set_default_model(document, None);
            }
            if stale_legacy {
                provider_edit::clear_default_provider(document);
            }
            Ok(())
        })?;
        Ok(())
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
    /// `None` keeps the window an overwritten row already has; a fresh row
    /// always carries one.
    window: Option<usize>,
    max_tokens: Option<usize>,
    vision: Option<bool>,
    effort: Option<String>,
    levels: Option<Vec<String>>,
    default: bool,
    /// The id was already in the file: an absent field means "leave it", not
    /// "reset the row a person tuned".
    existed: bool,
}

/// Ids and settings for `models` under `account`, decided against the document
/// under the lock: each id free of the file *and* of the ones planned before it
/// — two models of one batch must not be given the same id.
///
/// `reject_existing` refuses a model the account already has. When it is off,
/// the call is an upsert: an id already in the file is reused and its settings
/// are only changed where the caller spoke.
fn plan_models(
    document: &toml_edit::DocumentMut,
    account: &str,
    wire: &str,
    models: &[ModelInput<'_>],
    reject_existing: bool,
) -> Result<Vec<Planned>, BookError> {
    let mut existing = table_keys(document, "models");
    existing.extend(table_keys(document, "providers"));
    let mut taken = existing.clone();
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
        let default_id = format!("{account}/{model}");
        let (id, existed) = match input.id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(chosen) => {
                let already_taken = taken.iter().any(|t| t == chosen);
                let existing_row = existing.iter().any(|t| t == chosen);
                let already_planned = planned.iter().any(|p: &Planned| p.id == chosen);
                if already_taken && (reject_existing || !existing_row || already_planned) {
                    return Err(BookError::IdTaken(chosen.to_string()));
                }
                (chosen.to_string(), existing_row)
            }
            None => {
                let existing_row = existing.iter().any(|t| t == &default_id);
                let already_planned = planned.iter().any(|p: &Planned| p.id == default_id);
                if !reject_existing && existing_row && !already_planned {
                    (default_id, true)
                } else {
                    (
                        free_id(&default_id, |candidate| {
                            taken.iter().any(|t| t == candidate)
                        }),
                        false,
                    )
                }
            }
        };
        taken.push(id.clone());
        let window = if existed {
            input.window
        } else {
            Some(
                input
                    .window
                    .unwrap_or_else(|| default_context_window_for(wire)),
            )
        };
        planned.push(Planned {
            id,
            model,
            display_name: input
                .display_name
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string),
            window,
            max_tokens: input.max_tokens,
            vision: input.vision,
            effort: input.effort.map(str::to_string),
            levels: input.levels.map(<[String]>::to_vec),
            default: input.default,
            existed,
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

/// An absent field on an existing row is the caller staying silent, not asking
/// for the row to be reset; only a fresh row takes the default.
fn edit_or_keep<T>(value: Option<T>, existed: bool) -> Edit<T> {
    match value {
        Some(value) => Edit::Set(value),
        None if existed => Edit::Keep,
        None => Edit::Clear,
    }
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
                context_window: match model.window {
                    Some(window) => Edit::Set(window),
                    None => Edit::Keep,
                },
                supports_vision: edit_or_keep(model.vision, model.existed),
                reasoning_effort: edit_or_keep(model.effort.as_deref(), model.existed),
                reasoning_effort_levels: edit_or_keep(model.levels.as_deref(), model.existed),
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
            protocol: "openai-compatible",
            endpoint: "https://one.example.com/v1",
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

    /// A malformed header is a refusal about the input, not "the file could not
    /// be written": validation happens before the lock, so the error keeps its
    /// own kind and no placeholder text escapes.
    #[test]
    fn a_malformed_header_is_a_validation_refusal_not_a_write_failure() {
        let (book, path) = book("bad-header", HAND);
        let before = text(&path);
        let malformed =
            crate::provider_headers::HeaderChanges(std::collections::BTreeMap::from([(
                "Bad Name".to_string(),
                Some("secret".to_string()),
            )]));
        let refused = book
            .edit_account(
                "mine",
                &AccountEdit {
                    protocol: "openai-compatible",
                    endpoint: "https://one.example.com/v1",
                    headers: Some(&malformed),
                    ..Default::default()
                },
            )
            .expect_err("an invalid header name is refused");
        assert!(
            matches!(refused, BookError::InvalidHeader(_)),
            "{refused:?}"
        );
        assert!(!format!("{refused:?}").contains("refused"));
        assert_eq!(text(&path), before, "a refusal writes nothing");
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

    /// Two models of one batch never share an id, even when the same name is
    /// picked twice.
    #[test]
    fn one_batch_never_gives_two_models_one_id() {
        let (book, _) = book("batch-ids", HAND);
        let ids = book
            .add_models("mine", &[model("b"), model("b")], false)
            .unwrap();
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
                model: "a",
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
                model: "a",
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
                protocol: "openai-compatible",
                endpoint: "https://api.deepseek.com/v1",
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
        book.add_models("mine", &[model("b")], false).unwrap();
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
                }],
                true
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
            book.add_models("mine", &[model("c"), model("a")], true),
            Err(BookError::ModelExists("a".into()))
        );
        assert_eq!(
            book.add_models("mine", &[model("c"), model("c")], true),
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
                    protocol: "anthropic-compatible",
                    endpoint: "",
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
                    model: "m",
                    display_name: Edit::Set("Old"),
                    ..Default::default()
                }
            ),
            Err(BookError::LegacyNoDisplayName("old".into()))
        );
        book.edit_model(
            "old",
            &ModelEdit {
                model: "m",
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

    /// The panel's "add" is not "reset": adding a model the account already has
    /// is refused and the tuned row is left exactly as it was.
    #[test]
    fn adding_a_model_the_account_already_has_is_refused() {
        let (book, path) = book("add-existing", HAND);
        let before = text(&path);
        assert_eq!(
            book.add_model(&ModelInput {
                account: "mine",
                ..model("a")
            }),
            Err(BookError::ModelExists("a".into()))
        );
        assert_eq!(text(&path), before);
    }

    /// An upsert (the flows that re-add a model on purpose) reuses the existing
    /// row and only touches what it was given: the tuned capabilities and window
    /// survive, and a fresh id still gets its defaults.
    #[test]
    fn an_upserted_model_keeps_what_it_was_not_given() {
        let (book, _) = book("upsert", HAND);
        book.edit_model(
            "mine/a",
            &ModelEdit {
                model: "a",
                window: Some(200_000),
                vision: Edit::Set(true),
                effort: Edit::Set("high"),
                ..Default::default()
            },
        )
        .unwrap();
        let ids = book
            .add_models(
                "mine",
                &[ModelInput {
                    id: Some("mine/a"),
                    model: "a",
                    ..Default::default()
                }],
                false,
            )
            .unwrap();
        assert_eq!(ids, vec!["mine/a"], "the existing id is reused");
        let a = &book.load().models["mine/a"];
        assert_eq!(a.context_window, 200_000);
        assert_eq!(a.supports_vision, Some(true));
        assert_eq!(a.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(
            a.reasoning_effort_levels.as_deref(),
            Some(&["low".to_string(), "high".to_string()][..])
        );
        assert_eq!(a.max_tokens, Some(4096));

        let ids = book
            .add_models(
                "mine",
                &[ModelInput {
                    id: Some("mine/new"),
                    model: "new",
                    ..Default::default()
                }],
                false,
            )
            .unwrap();
        assert_eq!(ids, vec!["mine/new"]);
        assert!(book.load().models["mine/new"].context_window > 0);
    }
}
