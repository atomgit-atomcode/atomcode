//! Atomcode disk/TOML config system.
//!
//! Depends only on `atomcode-i18n` (a leaf) + serde/toml/anyhow, so every
//! stack layer can read `config.toml` without depending on a runtime/driver crate. See
//! `docs/superpowers/plans/2026-07-11-extract-atomcode-config.md`.

/// UI language selection (`Config.language`).
///
/// Lives in `atomcode-i18n` and is re-exported here: the language is one
/// choice for the whole process, and a screen that may not depend on this
/// crate still has to read it (`docs/adr/0022` §3). Every `atomcode_config::locale::…`
/// and `atomcode_config::i18n::…` path a caller already writes keeps working.
pub use atomcode_i18n::locale;

/// Localization message tables + `t()`/`Msg` — the product's table.
/// The screen's own table is `atomcode_i18n::screen`.
pub use atomcode_i18n::product as i18n;

/// Vendored leaf helpers (home-dir resolution) config needs.
pub mod util;

/// Which models accept pictures, judged by name when nothing else says.
mod vision_names;

/// `[network.proxy]` config types + process-env proxy policy. HTTP-owning crates
/// apply this policy to their own reqwest builders.
pub mod proxy;

/// Every server address the client talks to, each overridable by env with
/// today's value as the default.
pub mod endpoints;

/// Every name this build occupies locally — config dir, ports, executables,
/// self-update scratch files. The local-resources companion to `endpoints`.
pub mod distribution;

/// TLS-version policy for the explicit process-wide env ceiling and the
/// endpoint-scoped first-party fallback latch. Pure URL/env/atomic logic; HTTP
/// clients remain in their owning leaf/provider crates.
pub mod tls;

/// The `LspServerConfig` config type (`Config.lsp.servers`). The LSP runtime is
/// owned by `atomcode-capabilities::codeintel::lsp`.
pub mod lsp_registry;

/// The disk/TOML config system: [`Config`](config::Config) + all sub-configs,
/// load/save and paths.
pub mod config;

/// Transactional, cross-process-safe access to `config.toml`.
pub mod store;

/// A document the host keeps for the libraries — read, and edited in one step —
/// for the ones that hold secrets and may be kept encrypted, elsewhere, or both.
pub mod document;

/// Safe, UI-neutral catalog of editable non-provider settings.
pub mod settings;

/// The fields and colours `[ui.footer]` may name.
pub mod footer;

/// Writing provider accounts and model profiles into the config *document*,
/// without disturbing the rest of a person's file.
pub mod provider_edit;

/// Adding, editing and deleting provider accounts and models: the decisions
/// both the terminal panel and the web page make, made once.
pub mod provider_book;

/// What changed in each release (`CHANGELOG.md`, compiled in), and whether this
/// launch is the first after an upgrade.
pub mod changelog;

/// Pure parsers for OS system-proxy descriptions: Windows ProxyServer/ProxyOverride
/// and macOS `scutil --proxy` output → normalized HTTP(S)_PROXY / NO_PROXY values.
pub mod system_proxy;

/// Local scheduled-task model, file store, and next-run calculator.
pub mod schedule;

pub use config::{provider::ProviderConfig, Config};
pub use document::{DocumentResult, DocumentStore};
pub use store::{ConfigCommit, ConfigRevision, ConfigSnapshot, ConfigStore};

pub mod provider_headers;

pub mod mode_models;
pub mod provider_fingerprint;
pub mod vision_preprocessor;

#[cfg(windows)]
pub mod windows_private_file;
