//! Cross-process-safe `config.toml` transactions.
//!
//! The TUI and IDE daemons share one config file but live in different processes.
//! A transaction therefore locks a sibling lock file, re-reads the latest snapshot,
//! applies one delta, and atomically replaces the config. Consumers use the content
//! revision to reconcile cached UI/runtime state without treating mtimes as reliable.

use crate::i18n::{t, Msg};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use toml_edit::DocumentMut;

use crate::Config;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConfigRevision(String);

impl ConfigRevision {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let digest = Sha256::digest(bytes);
        Self(format!("{digest:x}"))
    }
}

#[derive(Clone, Debug)]
pub struct ConfigSnapshot {
    pub config: Config,
    pub revision: ConfigRevision,
}

#[derive(Clone, Debug)]
pub struct ConfigCommit {
    pub snapshot: ConfigSnapshot,
}

#[derive(Clone, Debug)]
pub struct ConfigStore {
    path: PathBuf,
    lock_path: PathBuf,
}

impl ConfigStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let lock_path = sibling_lock_path(&path);
        Self { path, lock_path }
    }

    pub fn default_store() -> Self {
        Self::new(Config::default_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read one internally-consistent config + revision snapshot.
    pub fn read(&self) -> Result<ConfigSnapshot> {
        // Best-effort one-time schema cleanup. Failure to rewrite (for example a
        // read-only config mounted into a container) must not turn a readable
        // configuration into a startup failure.
        let _ = self.remove_legacy_pricing();
        let _ = self.migrate_web_search_default();
        read_snapshot_tolerant(&self.path)
    }

    /// Upgrade the old Exa default once, preserving comments and unrelated data.
    /// Parsing applies the same migration in memory if this best-effort write fails.
    pub(crate) fn migrate_web_search_default(&self) -> Result<bool> {
        self.with_lock(false, |disk| {
            if disk.is_none() {
                return Ok(false);
            }
            let source = std::fs::read_to_string(&self.path)?;
            let mut document = source.parse::<DocumentMut>()?;
            let Some(table) = document
                .get_mut("web_search")
                .and_then(toml_edit::Item::as_table_like_mut)
            else {
                return Ok(false);
            };
            if table
                .get("auto_default_migrated")
                .and_then(toml_edit::Item::as_bool)
                == Some(true)
            {
                return Ok(false);
            }
            if table
                .get("provider")
                .and_then(toml_edit::Item::as_str)
                .is_some_and(|name| name.trim().eq_ignore_ascii_case("exa"))
            {
                table.insert("provider", toml_edit::value("auto"));
            }
            table.insert("auto_default_migrated", toml_edit::value(true));
            self.persist_document_locked(&document.to_string())?;
            Ok(true)
        })
    }

    /// Remove the retired provider/model `pricing` tables without disturbing
    /// comments, ordering, unknown keys, or quarantined provider text.
    pub(crate) fn remove_legacy_pricing(&self) -> Result<bool> {
        self.with_lock(false, |disk| {
            let Some(_disk) = disk else {
                return Ok(false);
            };
            let source = std::fs::read_to_string(&self.path).with_context(|| {
                t(Msg::ConfigFailedReadConfigDocument {
                    path: &self.path.display().to_string(),
                })
                .into_owned()
            })?;
            if !source.contains("pricing") {
                return Ok(false);
            }
            let mut document = source.parse::<DocumentMut>().with_context(|| {
                t(Msg::ConfigFailedParseConfigDocument {
                    path: &self.path.display().to_string(),
                })
                .into_owned()
            })?;
            let mut changed = false;
            for section in ["providers", "models"] {
                let Some(entries) = document
                    .get_mut(section)
                    .and_then(toml_edit::Item::as_table_like_mut)
                else {
                    continue;
                };
                for (_, entry) in entries.iter_mut() {
                    let Some(table) = entry.as_table_like_mut() else {
                        continue;
                    };
                    changed |= table.remove("pricing").is_some();
                }
            }
            if changed {
                self.persist_document_locked(&document.to_string())?;
            }
            Ok(changed)
        })
    }

    /// Apply one delta to the latest disk snapshot while holding the process-shared lock.
    pub fn update<F>(&self, mutate: F) -> Result<ConfigCommit>
    where
        F: FnOnce(&mut Config) -> Result<()>,
    {
        self.with_lock(false, |disk| {
            let mut next = disk
                .as_ref()
                .map(|snapshot| snapshot.config.clone())
                .unwrap_or_default();
            mutate(&mut next)?;
            let snapshot = self.persist_locked(&next, disk.as_ref().map(|s| &s.config))?;
            Ok(ConfigCommit { snapshot })
        })
    }

    /// Patch the latest TOML document while holding the same process-shared lock
    /// used by typed config transactions.
    ///
    /// Unlike [`Self::update`], this preserves comments, ordering, unknown keys,
    /// and provider sections byte-for-byte wherever `toml_edit` does not touch
    /// them. The resulting document is parsed through the tolerant config loader
    /// before it replaces the file, so a UI editor cannot persist an invalid
    /// non-provider setting or accidentally discard quarantined providers.
    pub fn update_document<F>(&self, mutate: F) -> Result<ConfigCommit>
    where
        F: FnOnce(&mut DocumentMut) -> Result<()>,
    {
        self.update_document_with_snapshot(|document, _| mutate(document))
    }

    /// Patch a document using the latest typed snapshot under the same lock.
    /// Validation failures leave the file untouched. An absent file has no snapshot.
    pub fn update_document_with_snapshot<F>(&self, mutate: F) -> Result<ConfigCommit>
    where
        F: FnOnce(&mut DocumentMut, Option<&ConfigSnapshot>) -> Result<()>,
    {
        self.update_document_with_base_revision(mutate)
            .map(|(_, commit)| commit)
    }

    /// Also return the revision of the exact bytes patched by this transaction.
    /// A missing document has no base revision.
    pub fn update_document_with_base_revision<F>(
        &self,
        mutate: F,
    ) -> Result<(Option<ConfigRevision>, ConfigCommit)>
    where
        F: FnOnce(&mut DocumentMut, Option<&ConfigSnapshot>) -> Result<()>,
    {
        self.with_lock(false, |disk| {
            let (source, base) = match std::fs::read_to_string(&self.path) {
                Ok(source) => {
                    let revision = ConfigRevision::from_bytes(source.as_bytes());
                    (source, Some(revision))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (String::new(), None),
                Err(error) => {
                    return Err(error).with_context(|| {
                        t(Msg::ConfigFailedReadConfigDocument {
                            path: &self.path.display().to_string(),
                        })
                        .into_owned()
                    })
                }
            };
            let mut document = source.parse::<DocumentMut>().with_context(|| {
                t(Msg::ConfigFailedParseConfigDocument {
                    path: &self.path.display().to_string(),
                })
                .into_owned()
            })?;
            mutate(&mut document, disk.as_ref())?;
            let content = document.to_string();
            let snapshot = self.persist_document_locked(&content)?;

            // Keep the snapshot observed by `with_lock` alive until after the
            // mutation. This makes it explicit that the document was patched
            // against the same locked generation, not a pre-lock cached copy.
            drop(disk);
            Ok((base, ConfigCommit { snapshot }))
        })
    }

    /// Restore an exact TOML document only if no process has changed the file
    /// since `expected_revision`. Intended for compensating a successful disk
    /// commit whose runtime application subsequently failed.
    pub fn replace_document_if_revision(
        &self,
        expected_revision: &ConfigRevision,
        content: &str,
    ) -> Result<Option<ConfigCommit>> {
        self.with_lock(false, |disk| {
            let Some(disk) = disk else { return Ok(None) };
            if &disk.revision != expected_revision {
                return Ok(None);
            }
            let snapshot = self.persist_document_locked(content)?;
            Ok(Some(ConfigCommit { snapshot }))
        })
    }

    /// Apply a delta only when the file still has `expected_revision`.
    ///
    /// This is intended for compensating writes after a later operation fails:
    /// a rollback must not overwrite a newer commit made by another process.
    /// `Ok(None)` means the snapshot advanced (or disappeared), so the caller
    /// must leave the newer state untouched and reconcile from disk.
    pub fn update_if_revision<F>(
        &self,
        expected_revision: &ConfigRevision,
        mutate: F,
    ) -> Result<Option<ConfigCommit>>
    where
        F: FnOnce(&mut Config) -> Result<()>,
    {
        self.with_lock(false, |disk| {
            let Some(disk) = disk else {
                return Ok(None);
            };
            if &disk.revision != expected_revision {
                return Ok(None);
            }
            let mut next = disk.config.clone();
            mutate(&mut next)?;
            let snapshot = self.persist_locked(&next, Some(&disk.config))?;
            Ok(Some(ConfigCommit { snapshot }))
        })
    }

    /// Compatibility path for callers that still own a complete Config snapshot.
    /// New mutation sites should prefer [`Self::update`] so unrelated concurrent edits
    /// cannot be overwritten.
    pub fn replace(&self, next: &Config) -> Result<ConfigCommit> {
        self.with_lock(true, |disk| {
            let snapshot = self.persist_locked(next, disk.as_ref().map(|s| &s.config))?;
            Ok(ConfigCommit { snapshot })
        })
    }

    fn with_lock<T>(
        &self,
        tolerate_invalid_disk: bool,
        operation: impl FnOnce(Option<ConfigSnapshot>) -> Result<T>,
    ) -> Result<T> {
        ensure_parent(&self.lock_path)?;
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&self.lock_path)
            .with_context(|| {
                t(Msg::ConfigFailedOpenConfigLock {
                    lock_path: &self.lock_path.display().to_string(),
                })
                .into_owned()
            })?;
        lock.lock_exclusive().with_context(|| {
            t(Msg::ConfigFailedLockConfig {
                lock_path: &self.lock_path.display().to_string(),
            })
            .into_owned()
        })?;

        let disk = if tolerate_invalid_disk {
            read_snapshot_for_replace(&self.path)?
        } else {
            // Tolerant read: a single malformed `[providers.<name>]` must not
            // block an unrelated write (e.g. `/model`). The invalid section is
            // isolated into `quarantined_providers` and re-emitted verbatim by
            // `persist_locked`, so the transaction succeeds without dropping the
            // user's text. Genuine syntax errors / non-UTF-8 still fail here.
            match read_snapshot_tolerant(&self.path) {
                Ok(snapshot) => Some(snapshot),
                Err(error) if is_not_found(&error) => None,
                Err(error) => return Err(error),
            }
        };
        let result = operation(disk);
        let unlock_result = FileExt::unlock(&lock).with_context(|| {
            t(Msg::ConfigFailedUnlockConfig {
                lock_path: &self.lock_path.display().to_string(),
            })
            .into_owned()
        });
        match (result, unlock_result) {
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
            (Ok(value), Ok(())) => Ok(value),
        }
    }

    fn persist_locked(&self, next: &Config, disk: Option<&Config>) -> Result<ConfigSnapshot> {
        ensure_parent(&self.path)?;
        let content = next.serialize_for_disk(disk)?;
        let content = preserve_unmodelled_sections(&self.path, content);
        atomic_replace(&self.path, content.as_bytes())?;
        // Parse tolerantly: the content we just wrote may legitimately carry a
        // preserved-but-invalid `[providers.<name>]` section (round-tripped from
        // `quarantined_providers`), which a strict parse would reject.
        let (config, _warnings) = Config::parse_disk_content_tolerant(&content, &self.path)?;
        Ok(ConfigSnapshot {
            config,
            revision: ConfigRevision::from_bytes(content.as_bytes()),
        })
    }

    fn persist_document_locked(&self, content: &str) -> Result<ConfigSnapshot> {
        // Validate before replacement. Tolerant parsing intentionally accepts
        // and quarantines malformed provider entries, matching all other store
        // transactions, while syntax errors and invalid ordinary fields fail.
        let (config, _warnings) = Config::parse_disk_content_tolerant(content, &self.path)?;
        ensure_parent(&self.path)?;
        atomic_replace(&self.path, content.as_bytes())?;
        Ok(ConfigSnapshot {
            config,
            revision: ConfigRevision::from_bytes(content.as_bytes()),
        })
    }
}

/// Keep top-level tables this build has no field for.
///
/// [`Config`] owns the settings it models; serializing it back therefore drops
/// everything else. That is not academic: the plugin market keeps its base in
/// `[market]` and reads the file directly, so saving a provider — the very next
/// thing a person does after configuring a market — deleted the market base and
/// left the panel saying "market not configured". Any other section a build does
/// not model had the same fate.
///
/// Only *whole tables* are carried over, and only when the new document does not
/// mention them and [`Config`] would not have written them: an emptied `[models]`
/// is left out of the new document too, and copying it back undid the deletion.
fn preserve_unmodelled_sections(path: &Path, rendered: String) -> String {
    let Ok(existing) = std::fs::read_to_string(path) else {
        return rendered;
    };
    let (Ok(old), Ok(mut new)) = (
        existing.parse::<DocumentMut>(),
        rendered.parse::<DocumentMut>(),
    ) else {
        // An unparseable file on either side is not worth failing the save over;
        // the caller already validated what it is about to write.
        return rendered;
    };
    let modelled = Config::parse_disk_content(&existing, path)
        .ok()
        .and_then(|config| toml::Table::try_from(config).ok())
        .unwrap_or_default();
    let mut carried = false;
    for (key, item) in old.iter() {
        if item.is_table_like() && !new.contains_key(key) && !modelled.contains_key(key) {
            new.insert(key, item.clone());
            carried = true;
        }
    }
    if carried {
        new.to_string()
    } else {
        rendered
    }
}

fn read_snapshot_for_replace(path: &Path) -> Result<Option<ConfigSnapshot>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| {
                t(Msg::ConfigFailedReadConfig {
                    path: &path.display().to_string(),
                })
                .into_owned()
            })
        }
    };
    let Ok(content) = std::str::from_utf8(&bytes) else {
        return Ok(None);
    };
    let Ok(config) = Config::parse_disk_content(content, path) else {
        return Ok(None);
    };
    Ok(Some(ConfigSnapshot {
        config,
        revision: ConfigRevision::from_bytes(&bytes),
    }))
}

fn sibling_lock_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| "config.toml".into());
    name.push(".lock");
    path.with_file_name(name)
}

fn ensure_parent(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent).with_context(|| {
            t(Msg::ConfigFailedCreateConfigDirectory {
                parent: &parent.display().to_string(),
            })
            .into_owned()
        })?;
    }
    Ok(())
}

fn read_snapshot_tolerant(path: &Path) -> Result<ConfigSnapshot> {
    let bytes = std::fs::read(path).with_context(|| {
        t(Msg::ConfigFailedReadConfig {
            path: &path.display().to_string(),
        })
        .into_owned()
    })?;
    let content = std::str::from_utf8(&bytes).with_context(|| {
        t(Msg::ConfigConfigNotUtf {
            path: &path.display().to_string(),
        })
        .into_owned()
    })?;
    let (config, _warnings) = Config::parse_disk_content_tolerant(content, path)?;
    Ok(ConfigSnapshot {
        config,
        revision: ConfigRevision::from_bytes(&bytes),
    })
}

fn atomic_replace(path: &Path, bytes: &[u8]) -> Result<()> {
    // Through a link to where the person keeps the file, rather than over the link.
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path = resolved.as_path();
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    #[cfg(windows)]
    let temp = crate::windows_private_file::tempfile_in(parent);
    #[cfg(not(windows))]
    let temp = tempfile::NamedTempFile::new_in(parent);
    let mut temp = temp.with_context(|| {
        t(Msg::ConfigFailedCreateTemporaryConfig {
            parent: &parent.display().to_string(),
        })
        .into_owned()
    })?;
    temp.write_all(bytes).with_context(|| {
        t(Msg::ConfigFailedWriteTemporaryConfig {
            path: &path.display().to_string(),
        })
        .into_owned()
    })?;
    #[cfg(unix)]
    keep_owner(temp.as_file(), path, parent);
    temp.as_file().sync_all().with_context(|| {
        t(Msg::ConfigFailedSyncTemporaryConfig {
            path: &path.display().to_string(),
        })
        .into_owned()
    })?;
    temp.persist(path)
        .map_err(|error| error.error)
        .with_context(|| {
            t(Msg::ConfigFailedAtomicallyReplaceConfig {
                path: &path.display().to_string(),
            })
            .into_owned()
        })?;

    // Persist the directory entry as well on platforms that support syncing directories.
    #[cfg(unix)]
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .with_context(|| {
            t(Msg::ConfigFailedSyncConfigDirectory {
                parent: &parent.display().to_string(),
            })
            .into_owned()
        })?;
    Ok(())
}

/// `sudo atomcode` works on the person's own config. A file it writes would be root's, and
/// the next start without sudo could not read it.
///
/// Where a file cannot be given away (a network share, a container) it is saved all the same.
#[cfg(unix)]
fn keep_owner(new: &std::fs::File, path: &Path, parent: &Path) {
    use std::os::unix::fs::MetadataExt;
    // Only root can; for anyone else the file is theirs, as it always was.
    if new.metadata().map_or(true, |new| new.uid() != 0) {
        return;
    }
    if let Ok(like) = std::fs::metadata(path).or_else(|_| std::fs::metadata(parent)) {
        let _ = std::os::unix::fs::fchown(new, Some(like.uid()), Some(like.gid()));
    }
}

fn is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_exa_is_migrated_once_without_losing_keys_or_later_choices() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# keep heading\n[web_search]\nprovider = 'Exa'\napi_key = 'fixture-key'\ncustom = 42\n",
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(config.web_search.provider, "auto");
        assert_eq!(config.web_search.api_key.as_deref(), Some("fixture-key"));
        let migrated = std::fs::read_to_string(&path).unwrap();
        assert!(migrated.contains("# keep heading"));
        assert!(migrated.contains("custom = 42"));
        assert!(migrated.contains("auto_default_migrated = true"));
        let store = ConfigStore::new(&path);
        assert_eq!(store.read().unwrap().config.web_search.provider, "auto");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), migrated);
        store
            .update(|config| {
                config.web_search.provider = "exa".into();
                Ok(())
            })
            .unwrap();
        assert_eq!(Config::load(&path).unwrap().web_search.provider, "exa");
        assert_eq!(store.read().unwrap().config.web_search.provider, "exa");
    }

    #[test]
    fn search_migration_keeps_other_providers_and_works_without_a_disk_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[web_search]\nprovider = 'tavily'\n").unwrap();
        let store = ConfigStore::new(&path);
        assert_eq!(store.read().unwrap().config.web_search.provider, "tavily");
        assert!(
            Config::load(&path)
                .unwrap()
                .web_search
                .auto_default_migrated
        );
        // This pure parser is also the fallback when a read-only config cannot
        // be rewritten. Environment overrides remain applied afterwards.
        let legacy = "[web_search]\nprovider = 'exa'\napi_key = 'fixture-key'\n";
        let config = Config::parse_disk_content(legacy, &path).unwrap();
        assert_eq!(config.web_search.provider, "auto");
        assert!(config.web_search.auto_default_migrated);
        let (config, _) = Config::parse_disk_content_tolerant(legacy, &path).unwrap();
        assert_eq!(config.web_search.provider, "auto");
        assert_eq!(Config::load(&path).unwrap().web_search.provider, "tavily");
        // Block the lock-file path to exercise the real best-effort failure
        // boundary without relying on chmod (which does not constrain root).
        let blocked = dir.path().join("blocked.toml");
        std::fs::write(&blocked, legacy).unwrap();
        std::fs::create_dir(sibling_lock_path(&blocked)).unwrap();
        assert_eq!(Config::load(&blocked).unwrap().web_search.provider, "auto");
        assert_eq!(std::fs::read_to_string(blocked).unwrap(), legacy);
    }

    #[test]
    fn read_removes_only_legacy_pricing_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let source = r#"# keep this heading
default_provider = "custom"
mystery_flag = "pricing stays in this value"

[providers.custom]
type = "openai"
model = "demo"
custom_provider_key = 42

[providers.custom.pricing]
input_per_million = 1.0
output_per_million = 2.0

[provider_accounts.account]
provider = "openai"

[models.profile]
account = "account"
model = "profile-model"

[models.profile.pricing]
input_per_million = 3.0
output_per_million = 4.0
"#;
        std::fs::write(&path, source).unwrap();

        let snapshot = ConfigStore::new(&path).read().unwrap();
        assert_eq!(snapshot.config.providers["custom"].model, "demo");
        assert_eq!(snapshot.config.models["profile"].model, "profile-model");

        let migrated = std::fs::read_to_string(&path).unwrap();
        assert!(migrated.contains("# keep this heading"));
        assert!(migrated.contains("custom_provider_key = 42"));
        assert!(migrated.contains("mystery_flag = \"pricing stays in this value\""));
        assert!(!migrated.contains("[providers.custom.pricing]"));
        assert!(!migrated.contains("[models.profile.pricing]"));
        assert!(!migrated.contains("per_million"));
    }

    /// A section this build does not model must survive a save.
    ///
    /// The plugin market keeps `[market] base` in `config.toml` and reads the file
    /// directly. Saving a provider used to serialize `Config` over the file, which
    /// dropped that section — so configuring a market and then adding a provider left
    /// the panel saying "market not configured" (seen on a device).
    #[test]
    fn saving_keeps_sections_the_config_type_does_not_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"[market]
base = "https://example.invalid/market"
media_base = "https://example.invalid/media"

[providers.old]
type = "openai"
model = "demo"
"#,
        )
        .unwrap();

        let store = ConfigStore::new(&path);
        let mut next = store.read().unwrap().config.clone();
        next.providers.insert(
            "new".into(),
            serde_json::from_value(serde_json::json!({
                "type": "openai", "model": "demo", "base_url": "https://example.invalid/v1"
            }))
            .unwrap(),
        );
        next.save(&path).unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("[market]"), "{written}");
        assert!(
            written.contains("https://example.invalid/market"),
            "{written}"
        );
        assert!(written.contains("media_base"), "{written}");
        assert!(written.contains("[providers.new]"), "{written}");
    }

    /// A section this build does write is left out because it is empty now, not
    /// because it is unknown: bringing it back would undo the deletion.
    #[test]
    fn deleting_the_last_model_or_account_deletes_it() {
        for old in [
            "[models.\"x/a\"]\naccount = \"x\"\nmodel = \"a\"\n\n[provider_accounts.x]\nprovider = \"openai\"\n",
            "models = { \"x/a\" = { account = \"x\", model = \"a\" } }\nprovider_accounts = { x = { provider = \"openai\" } }\n",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, format!("market = {{ base = \"kept\" }}\n{old}")).unwrap();
            ConfigStore::new(&path)
                .update(|config| {
                    assert_eq!((config.models.len(), config.provider_accounts.len()), (1, 1));
                    config.models.clear();
                    config.provider_accounts.clear();
                    Ok(())
                })
                .unwrap();
            let written = std::fs::read_to_string(&path).unwrap();
            assert!(!written.contains("x/a") && !written.contains("[provider_accounts"), "{written}");
            assert!(written.contains("kept"), "{written}");
        }
    }

    /// The same section written inline is the same section.
    #[test]
    fn saving_keeps_an_unmodelled_section_written_inline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "market = { base = \"https://example.invalid/market\" }\n\n[providers.old]\ntype = \"openai\"\nmodel = \"demo\"\n",
        )
        .unwrap();
        ConfigStore::new(&path)
            .update(|config| {
                config.default_provider = "old".into();
                Ok(())
            })
            .unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let document = written.parse::<DocumentMut>().unwrap();
        assert_eq!(
            document["market"]["base"].as_str(),
            Some("https://example.invalid/market"),
            "{written}"
        );
        assert_eq!(document["default_provider"].as_str(), Some("old"));
    }

    #[test]
    fn document_update_preserves_comments_unknown_keys_and_provider_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let source = r#"# keep this heading
auto_update = true # keep inline
mystery_flag = "untouched"

[telemetry]
enabled = true

[providers.Custom]
type = "openai"
api_key = "secret"
model = "demo"
base_url = "https://example.invalid/v1"
custom_provider_key = 42
"#;
        std::fs::write(&path, source).unwrap();

        ConfigStore::new(&path)
            .update_document(|document| {
                document["telemetry"]["enabled"] = toml_edit::value(false);
                Ok(())
            })
            .unwrap();

        let updated = std::fs::read_to_string(path).unwrap();
        assert!(updated.contains("# keep this heading"));
        assert!(updated.contains("auto_update = true # keep inline"));
        assert!(updated.contains("mystery_flag = \"untouched\""));
        assert!(updated.contains("custom_provider_key = 42"));
        assert!(updated.contains("enabled = false"));
    }

    #[test]
    fn invalid_document_update_does_not_replace_disk_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let source = "auto_update = true\n";
        std::fs::write(&path, source).unwrap();

        let result = ConfigStore::new(&path).update_document(|document| {
            document["auto_update"] = toml_edit::value("not-a-boolean");
            Ok(())
        });

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), source);
    }

    #[test]
    fn document_rollback_is_revision_guarded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "auto_update = true # original\n";
        std::fs::write(&path, original).unwrap();
        let store = ConfigStore::new(&path);
        let changed = store
            .update_document(|document| {
                document["auto_update"] = toml_edit::value(false);
                Ok(())
            })
            .unwrap();

        let rolled_back = store
            .replace_document_if_revision(&changed.snapshot.revision, original)
            .unwrap();
        assert!(rolled_back.is_some());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        let stale = store
            .replace_document_if_revision(&changed.snapshot.revision, "auto_update = false\n")
            .unwrap();
        assert!(stale.is_none());
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }
}
