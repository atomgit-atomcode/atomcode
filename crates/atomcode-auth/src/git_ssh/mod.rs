//! Explicit, OS-backed SSH registrations. No model-facing API returns a passphrase.
mod agent;
mod loader;
mod vault;

use anyhow::{bail, Result};
use atomcode_config::i18n::{t, Msg};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use vault::{SystemVault, Vault};
use zeroize::Zeroizing;

pub use agent::AgentUnidentified;

pub const WORKER_COMMAND: &str = "__ssh-key-worker";

/// Keep the version-1 boolean wire format. A disabled record is the durable
/// identity of a deletion that still needs to be confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
enum BindingState {
    Active,
    PendingCleanup,
}

impl From<bool> for BindingState {
    fn from(active: bool) -> Self {
        if active {
            Self::Active
        } else {
            Self::PendingCleanup
        }
    }
}

impl From<BindingState> for bool {
    fn from(state: BindingState) -> Self {
        state == BindingState::Active
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    path: PathBuf,
    digest: String,
    namespace: String,
    lifetime_secs: Option<u32>,
    #[serde(rename = "active")]
    state: BindingState,
}
#[derive(Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    version: u32,
    keys: Vec<Binding>,
}
fn registry_path(root: &Path) -> PathBuf {
    root.join("auth").join("ssh-keys.json")
}

fn read_registry(root: &Path) -> Result<Registry> {
    let path = registry_path(root);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Registry {
                version: 1,
                keys: Vec::new(),
            })
        }
        Err(_) => bail!(t(Msg::AuthInspectSshRegistrations)),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 65536 {
        bail!(t(Msg::AuthInvalidSshRegistrationFile));
    }
    let registry: Registry = serde_json::from_slice(&fs::read(path)?)
        .map_err(|_| anyhow::anyhow!(t(Msg::AuthInvalidSshRegistrationMetadata)))?;
    if registry.version != 1 || registry.keys.len() > 8 {
        bail!(t(Msg::AuthUnsupportedSshRegistrationMetadata));
    }
    for key in &registry.keys {
        validate_lifetime(key.lifetime_secs)?;
    }
    Ok(registry)
}
fn lock(root: &Path) -> Result<File> {
    let directory = root.join("auth");
    fs::create_dir_all(&directory)?;
    if fs::symlink_metadata(&directory)?.file_type().is_symlink() {
        bail!(t(Msg::AuthSshRegistrationDirectoryCannotSymlink));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    }
    let path = directory.join("ssh-keys.lock");
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        bail!(t(Msg::AuthInvalidSshRegistrationLock));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock_exclusive()
        .map_err(|_| anyhow::anyhow!(t(Msg::AuthSshRegistrationsBusy)))?;
    Ok(file)
}
fn write_registry(root: &Path, registry: &Registry) -> Result<()> {
    let path = registry_path(root);
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(&serde_json::to_vec_pretty(registry)?)?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|_| anyhow::anyhow!(t(Msg::AuthCommitSshRegistrations)))?;
    Ok(())
}
fn validate_lifetime(seconds: Option<u32>) -> Result<()> {
    if seconds.is_some_and(|seconds| !(60..=86400).contains(&seconds)) {
        bail!(t(Msg::AuthSshKeyLifetimeSeconds));
    }
    Ok(())
}
fn digest(path: &Path) -> Result<String> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() > 256 * 1024 {
        bail!(t(Msg::AuthSshKeyRegularFileMostKib));
    }
    let mut bytes = Zeroizing::new(Vec::new());
    File::open(path)?
        .take(256 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 256 * 1024 {
        bail!(t(Msg::AuthSshKeyTooLarge));
    }
    Ok(format!("{:x}", Sha256::digest(&*bytes)))
}
fn namespace(root: &Path) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&fs::canonicalize(root)?)?)
    ))
}
fn account(binding: &Binding) -> Result<String> {
    let bytes = serde_json::to_vec(&(&binding.namespace, &binding.path, &binding.digest))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
fn verified(root: &Path, binding: &Binding) -> Result<()> {
    if binding.namespace != namespace(root)?
        || !binding.path.is_absolute()
        || fs::canonicalize(&binding.path)? != binding.path
        || digest(&binding.path)? != binding.digest
    {
        bail!(t(Msg::AuthRegisteredSshKeyChangedForgetRegister));
    }
    Ok(())
}

/// Registration is an explicit CLI action, with a passphrase supplied by hidden
/// terminal input. Validate by loading before persisting anything.
pub fn remember(
    root: &Path,
    key: &Path,
    lifetime: Option<u32>,
    secret: Zeroizing<String>,
) -> Result<()> {
    remember_with(root, key, lifetime, secret, &SystemVault, loader::load)
}

fn remember_with(
    root: &Path,
    key: &Path,
    lifetime: Option<u32>,
    secret: Zeroizing<String>,
    vault: &dyn Vault,
    load: impl FnOnce(&Path, Option<u32>, &str) -> Result<()>,
) -> Result<()> {
    remember_with_cancellation(root, key, lifetime, secret, vault, load, &|| false)
}

/// A host-owned cancellation flag is checked around irreversible native calls.
/// Cancellation never enables a saved registration; agent keys may remain loaded.
pub fn remember_cancellable(
    root: &Path,
    key: &Path,
    lifetime: Option<u32>,
    secret: Zeroizing<String>,
    cancelled: impl Fn() -> bool,
) -> Result<()> {
    remember_with_cancellation(
        root,
        key,
        lifetime,
        secret,
        &SystemVault,
        loader::load,
        &cancelled,
    )
}

fn remember_with_cancellation(
    root: &Path,
    key: &Path,
    lifetime: Option<u32>,
    secret: Zeroizing<String>,
    vault: &dyn Vault,
    load: impl FnOnce(&Path, Option<u32>, &str) -> Result<()>,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    if cancelled() {
        bail!(t(Msg::AuthSshRegistrationCancelled));
    }
    validate_lifetime(lifetime)?;
    loader::validate_passphrase(&secret)?;
    let _lock = lock(root)?;
    let mut registry = read_registry(root)?;
    let path = fs::canonicalize(key)?;
    // Reclaim a failed save/delete before checking duplicates and capacity.
    repair_locked(root, &mut registry, vault, cancelled)?;
    if let Some(existing) = registry.keys.iter().find(|k| k.path == path) {
        bail!(t(match existing.state {
            BindingState::Active => Msg::AuthSshKeyAlreadyRegisteredForgetBefore,
            BindingState::PendingCleanup => Msg::AuthAutomaticLoadingDisabledKeyringDeletionFailed,
        }));
    }
    if registry.keys.len() >= 8 {
        bail!(t(Msg::AuthMostEightSshKeysRegistered));
    }
    let binding = Binding {
        digest: digest(&path)?,
        namespace: namespace(root)?,
        path,
        lifetime_secs: lifetime,
        state: BindingState::PendingCleanup,
    };
    if cancelled() {
        bail!(t(Msg::AuthSshRegistrationCancelled));
    }
    load(&binding.path, lifetime, &secret)?;
    if cancelled() {
        bail!(t(Msg::AuthSshRegistrationCancelledAgentKeyRemain));
    }
    verified(root, &binding)?;
    let account = account(&binding)?;
    // Persist a disabled registration first, so every uncertain keyring write
    // has a durable cleanup identity for automatic or explicit removal.
    registry.keys.push(binding);
    write_registry(root, &registry)?;
    if cancelled() {
        bail!(t(Msg::AuthSshRegistrationCancelledAutomaticLoadingDisabled));
    }
    vault
        .set(&account, &secret)
        .map_err(|_| anyhow::anyhow!(t(Msg::AuthOsKeyringSaveFailedAutomaticLoading)))?;
    if cancelled() {
        if vault.delete(&account).is_ok() {
            registry.keys.pop();
            write_registry(root, &registry)?;
        }
        bail!(t(
            Msg::AuthSshRegistrationCancelledAutomaticLoadingDisabled2
        ));
    }
    registry.keys.last_mut().unwrap().state = BindingState::Active;
    if write_registry(root, &registry).is_err() {
        // The on-disk registration remains disabled. Keep it for cleanup even
        // if deleting the keyring item fails; never lose the account binding.
        let cleared = vault.delete(&account).is_ok();
        bail!(if cleared {
            t(Msg::AuthSshRegistrationCommitFailedSavedPassphrase)
        } else {
            t(Msg::AuthSshRegistrationCommitFailedAutomaticLoading)
        });
    }
    Ok(())
}

/// Stop future automatic loading first. Other agents and already-loaded keys
/// remain governed by their own lifetimes; never clear unrelated agent keys.
pub fn forget(root: &Path, key: &Path) -> Result<()> {
    forget_with(root, key, &SystemVault)
}
fn forget_with(root: &Path, key: &Path, vault: &dyn Vault) -> Result<()> {
    if read_registry(root)?.keys.is_empty() {
        bail!(t(Msg::AuthSshKeyNotRegistered));
    }
    let _lock = lock(root)?;
    let mut registry = read_registry(root)?;
    let path = if registry.keys.iter().any(|binding| binding.path == key) {
        key.to_path_buf()
    } else {
        fs::canonicalize(key).unwrap_or_else(|_| key.to_path_buf())
    };
    let index = registry
        .keys
        .iter()
        .position(|k| k.path == path)
        .ok_or_else(|| anyhow::anyhow!(t(Msg::AuthSshKeyRegisteredUseAbsoluteRegistered)))?;
    registry.keys[index].state = BindingState::PendingCleanup;
    let account = account(&registry.keys[index])?;
    write_registry(root, &registry)?;
    vault
        .delete(&account)
        .map_err(|_| anyhow::anyhow!(t(Msg::AuthAutomaticLoadingDisabledKeyringDeletionFailed)))?;
    registry.keys.remove(index);
    write_registry(root, &registry)
}

/// Retry only disabled registrations owned by this home. Keep a failed
/// deletion in the index, even when other deletions in the same batch succeed.
fn repair_locked(
    root: &Path,
    registry: &mut Registry,
    vault: &dyn Vault,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let home = namespace(root)?;
    let before = registry.keys.len();
    let mut index = 0;
    while index < registry.keys.len() {
        let key = &registry.keys[index];
        if cancelled() {
            break;
        }
        if key.state == BindingState::PendingCleanup
            && key.namespace == home
            && !registry
                .keys
                .iter()
                .any(|other| other.state == BindingState::Active && other.path == key.path)
            && vault.delete(&account(key)?).is_ok()
        {
            registry.keys.remove(index);
        } else {
            index += 1;
        }
    }
    if registry.keys.len() != before {
        write_registry(root, registry)?;
    }
    Ok(())
}

fn repair_pending_with(root: &Path, vault: &dyn Vault) -> Result<()> {
    let _lock = lock(root)?;
    let mut registry = read_registry(root)?;
    repair_locked(root, &mut registry, vault, &|| false)?;
    if registry
        .keys
        .iter()
        .any(|k| k.state == BindingState::PendingCleanup)
    {
        bail!(t(Msg::AuthAutomaticLoadingDisabledKeyringDeletionFailed));
    }
    Ok(())
}

/// Called in the bounded worker, where keychain interaction can safely be disabled.
fn repair_pending(root: &Path) -> Result<()> {
    if !read_registry(root)?
        .keys
        .iter()
        .any(|k| k.state == BindingState::PendingCleanup)
    {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    let _no_ui = security_framework::os::macos::keychain::SecKeychain::disable_user_interaction()?;
    repair_pending_with(root, &SystemVault)
}

/// Observations are never persisted. A temporarily locked vault cannot turn
/// an active registration into a deletion request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationState {
    Active,
    PendingCleanup,
    Missing,
    Unavailable,
}

#[derive(Default, Debug, PartialEq, Eq, Serialize)]
pub struct RegistrationStatus {
    pub registered_keys: usize,
    pub pending_cleanup: usize,
    pub missing_credentials: usize,
    pub unavailable_credentials: usize,
}

/// Safe UI metadata: no key contents, namespace IDs, hashes or passphrases.
#[derive(Clone)]
pub struct RegisteredKey {
    pub path: PathBuf,
    pub lifetime_secs: Option<u32>,
    pub state: RegistrationState,
}

fn registered_keys_with(
    root: &Path,
    mut check: impl FnMut(usize) -> Option<i32>,
) -> Result<Vec<RegisteredKey>> {
    let registry = read_registry(root)?;
    let mut active_index = 0;
    let keys = registry
        .keys
        .iter()
        .map(|key| {
            let state = match key.state {
                BindingState::PendingCleanup => RegistrationState::PendingCleanup,
                BindingState::Active => {
                    let observed = check(active_index);
                    active_index += 1;
                    match observed {
                        Some(PRESENT) => RegistrationState::Active,
                        Some(MISSING) => RegistrationState::Missing,
                        _ => RegistrationState::Unavailable,
                    }
                }
            };
            RegisteredKey {
                path: key.path.clone(),
                lifetime_secs: key.lifetime_secs,
                state,
            }
        })
        .collect();
    // The worker addresses the active list by index. Do not attribute a result
    // to the wrong path if another host changed the list during the probes.
    if active_index > 0 && registry != read_registry(root)? {
        bail!(t(Msg::AuthSshRegistrationsBusy));
    }
    Ok(keys)
}

pub fn registered_keys(root: &Path) -> Result<Vec<RegisteredKey>> {
    let executable = std::env::current_exe()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    registered_keys_with(root, |index| {
        run_worker(root, &executable, &format!("check-{index}"), &|| {
            Instant::now() >= deadline
        })
        .ok()
        .flatten()
    })
}

impl RegistrationStatus {
    fn from_keys(keys: &[RegisteredKey]) -> Self {
        let mut report = Self::default();
        for key in keys {
            match key.state {
                RegistrationState::Active => report.registered_keys += 1,
                RegistrationState::PendingCleanup => report.pending_cleanup += 1,
                RegistrationState::Missing => report.missing_credentials += 1,
                RegistrationState::Unavailable => report.unavailable_credentials += 1,
            }
        }
        report
    }
}

/// Used only when the user explicitly chooses credential removal at uninstall.
/// A deletion failure preserves the disabled registration for a later retry.
pub fn forget_all(root: &Path) -> Result<()> {
    let paths: Vec<_> = read_registry(root)?
        .keys
        .into_iter()
        .map(|key| key.path)
        .collect();
    for path in paths {
        forget(root, &path)?;
    }
    Ok(())
}

pub fn registration_status(root: &Path) -> Result<RegistrationStatus> {
    Ok(RegistrationStatus::from_keys(&registered_keys(root)?))
}

/// Startup must also schedule maintenance on a pending-only registry.
pub fn has_registrations(root: &Path) -> Result<bool> {
    Ok(!read_registry(root)?.keys.is_empty())
}

/// Public counts only include keys with a confirmed OS credential.
pub fn registered_count(root: &Path) -> Result<usize> {
    Ok(registration_status(root)?.registered_keys)
}

/// Worker indices stay stable even if an earlier credential is missing.
fn configured_count(root: &Path) -> Result<usize> {
    Ok(read_registry(root)?
        .keys
        .iter()
        .filter(|k| k.state == BindingState::Active)
        .count())
}

// Only an explicit status code can confirm an entry. A worker crash, timeout
// or unsupported backend cannot be taken as evidence of deletion.
const PRESENT: i32 = 10;
const MISSING: i32 = 11;

fn check_worker(root: &Path, index: usize, vault: &dyn Vault) -> Result<i32> {
    let registry = read_registry(root)?;
    let key = registry
        .keys
        .iter()
        .filter(|key| key.state == BindingState::Active)
        .nth(index)
        .ok_or_else(|| anyhow::anyhow!(t(Msg::AuthSshRegistrationNoLongerExists)))?;
    if key.namespace != namespace(root)? {
        bail!(t(Msg::AuthRegisteredSshKeyChangedForgetRegister));
    }
    Ok(if vault.contains(&account(key)?)? {
        PRESENT
    } else {
        MISSING
    })
}

fn unlock_worker(root: &Path, index: usize) -> Result<()> {
    if configured_count(root)? <= index {
        bail!(t(Msg::AuthSshRegistrationNoLongerExists));
    }
    agent::verify(None)?;
    unlock_with(root, index, &SystemVault, loader::load)
}
fn unlock_with(
    root: &Path,
    index: usize,
    vault: &dyn Vault,
    load: impl FnOnce(&Path, Option<u32>, &str) -> Result<()>,
) -> Result<()> {
    if read_registry(root)?
        .keys
        .iter()
        .filter(|k| k.state == BindingState::Active)
        .nth(index)
        .is_none()
    {
        bail!(t(Msg::AuthSshRegistrationNoLongerExists));
    }
    let _lock = lock(root)?;
    let registry = read_registry(root)?;
    let key = registry
        .keys
        .iter()
        .filter(|k| k.state == BindingState::Active)
        .nth(index)
        .ok_or_else(|| anyhow::anyhow!(t(Msg::AuthSshRegistrationNoLongerExists)))?;
    verified(root, key)?;
    let secret = vault.get(&account(key)?)?;
    loader::validate_passphrase(&secret)?;
    load(&key.path, key.lifetime_secs, &secret)?;
    verified(root, key)
}

/// Must run before logging/telemetry in both host executables. This entry point
/// can load a registered key but can never print or return its passphrase.
pub fn worker_exit_code() -> Option<i32> {
    let args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_none_or(|s| s != WORKER_COMMAND) {
        return None;
    }
    // A worker owns its session, so timeout cleanup cannot signal the host's
    // terminal/process group. The watchdog also ends a worker whose host is
    // gone (killed, crashed: nothing of the host's own cleanup ran) and bounds
    // one whose native keyring call is blocked.
    //
    // The host names itself in the request: asked for here, the parent of a
    // worker whose host is already gone would be whoever adopted it.
    #[cfg(unix)]
    let host = args.get(4).and_then(|s| s.to_str()?.parse::<i32>().ok());
    #[cfg(unix)]
    let orphaned = move || Some(unsafe { libc::getppid() }) != host;
    #[cfg(unix)]
    if orphaned() {
        return Some(1);
    }
    #[cfg(unix)]
    unsafe {
        if libc::setsid() == -1 && libc::getsid(0) != libc::getpid() {
            return Some(1);
        }
    }
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(35);
        while Instant::now() < deadline {
            // An orphan is handed to another parent.
            #[cfg(unix)]
            if orphaned() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        #[cfg(unix)]
        unsafe {
            libc::kill(-libc::getpid(), libc::SIGKILL);
        }
        std::process::exit(2);
    });
    if args.len() != 5 {
        return Some(1);
    }
    let root = Path::new(&args[2]);
    let action = args[3].to_str().unwrap_or_default();
    if action == "repair" {
        return Some(if repair_pending(root).is_ok() { 0 } else { 1 });
    }
    if let Some(index) = action.strip_prefix("check-") {
        return Some(
            index
                .parse()
                .ok()
                .and_then(|i| check_worker(root, i, &SystemVault).ok())
                .unwrap_or(1),
        );
    }
    Some(
        if action
            .parse()
            .is_ok_and(|index| unlock_worker(root, index).is_ok())
        {
            0
        } else {
            1
        },
    )
}

/// A bounded worker keeps native keyring IPC and PTY handling out of the live
/// runtime. Empty registrations are a no-op and create no files or processes.
pub fn unlock_registered(root: &Path, executable: &Path) -> Result<usize> {
    unlock_registered_cancellable(root, executable, || false)
}

pub fn unlock_registered_cancellable(
    root: &Path,
    executable: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<usize> {
    let registry = read_registry(root)?;
    let count = registry
        .keys
        .iter()
        .filter(|k| k.state == BindingState::Active)
        .count();
    // Cleanup failures should be visible, but must not block unrelated active keys.
    let pending = registry.keys.len() != count;
    let repaired = !pending || run_worker(root, executable, "repair", &cancelled)? == Some(0);
    for index in 0..count {
        if run_worker(root, executable, &index.to_string(), &cancelled)? != Some(0) {
            bail!(t(Msg::AuthSshKeyLoadingFailedCheckAgent));
        }
    }
    if !repaired {
        bail!(t(Msg::AuthAutomaticLoadingDisabledKeyringDeletionFailed));
    }
    Ok(count)
}

fn run_worker(
    root: &Path,
    executable: &Path,
    action: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<i32>> {
    if cancelled() {
        bail!(t(Msg::AuthSshLoadingCancelledAlreadyLoadedIdentities));
    }
    let mut command = Command::new(executable);
    command
        .arg(WORKER_COMMAND)
        .arg(root)
        .arg(action)
        .arg(std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for name in [
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
    ] {
        command.env_remove(name);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .map_err(|_| anyhow::anyhow!(t(Msg::AuthStartSshKeyLoadingWorker)))?;
    let deadline = Instant::now() + Duration::from_secs(35);
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Err(_) => {
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            _ => {}
        }
        if cancelled() || Instant::now() >= deadline {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    #[derive(Default)]
    struct TestVault {
        values: RefCell<HashMap<String, String>>,
        fail_set: Cell<bool>,
        fail_delete: Cell<bool>,
        locked: Cell<bool>,
    }
    impl Vault for TestVault {
        fn contains(&self, account: &str) -> Result<bool> {
            if self.locked.get() {
                bail!("test locked");
            }
            Ok(self.values.borrow().contains_key(account))
        }
        fn set(&self, account: &str, value: &str) -> Result<()> {
            if self.fail_set.get() {
                bail!("test storage unavailable");
            }
            self.values
                .borrow_mut()
                .insert(account.into(), value.into());
            Ok(())
        }
        fn get(&self, account: &str) -> Result<Zeroizing<String>> {
            if self.locked.get() {
                bail!("test locked");
            }
            self.values
                .borrow()
                .get(account)
                .cloned()
                .map(Zeroizing::new)
                .ok_or_else(|| anyhow::anyhow!("missing"))
        }
        fn delete(&self, account: &str) -> Result<()> {
            if self.fail_delete.get() {
                bail!("test delete failed");
            }
            self.values.borrow_mut().remove(account);
            Ok(())
        }
    }
    fn key(root: &Path) -> PathBuf {
        let path = root.join("key");
        fs::write(&path, "test encrypted key bytes").unwrap();
        path
    }
    fn accept(_: &Path, _: Option<u32>, _: &str) -> Result<()> {
        Ok(())
    }
    fn inspected(root: &Path, vault: &TestVault) -> Vec<RegisteredKey> {
        registered_keys_with(root, |index| check_worker(root, index, vault).ok()).unwrap()
    }

    #[test]
    fn version_one_booleans_round_trip_without_changing_the_wire_format() {
        let data = serde_json::json!({"version":1,"keys":[
            {"path":"key1","digest":"a","namespace":"n","lifetime_secs":null,"active":true},
            {"path":"key2","digest":"b","namespace":"n","lifetime_secs":60,"active":false}
        ]});
        let registry: Registry = serde_json::from_value(data.clone()).unwrap();
        assert_eq!(registry.keys[0].state, BindingState::Active);
        assert_eq!(registry.keys[1].state, BindingState::PendingCleanup);
        assert_eq!(serde_json::to_value(registry).unwrap(), data);
    }

    #[test]
    fn status_distinguishes_missing_from_unavailable_without_mutating_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let vault = TestVault::default();
        remember_with(
            root,
            &key(root),
            None,
            Zeroizing::new("test-secret".into()),
            &vault,
            accept,
        )
        .unwrap();
        let original = fs::read(registry_path(root)).unwrap();
        let report = || RegistrationStatus::from_keys(&inspected(root, &vault));
        assert_eq!(report().registered_keys, 1);
        vault.locked.set(true);
        assert_eq!(
            report(),
            RegistrationStatus {
                unavailable_credentials: 1,
                ..Default::default()
            }
        );
        vault.locked.set(false);
        assert_eq!(report().registered_keys, 1);
        vault.values.borrow_mut().clear();
        assert!(unlock_with(root, 0, &vault, |_, _, _| panic!("no secret to load")).is_err());
        assert_eq!(
            report(),
            RegistrationStatus {
                missing_credentials: 1,
                ..Default::default()
            }
        );
        repair_pending_with(root, &vault).unwrap();
        assert_eq!(fs::read(registry_path(root)).unwrap(), original);
    }

    #[test]
    fn pending_cleanup_is_retried_without_loading_or_deleting_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let vault = TestVault::default();
        let first = key(root);
        let second = root.join("second");
        fs::write(&second, "second key").unwrap();
        for path in [&first, &second] {
            remember_with(
                root,
                path,
                None,
                Zeroizing::new("test-secret".into()),
                &vault,
                accept,
            )
            .unwrap();
        }
        vault.fail_delete.set(true);
        assert!(forget_with(root, &first, &vault).is_err());
        assert!(repair_pending_with(root, &vault).is_err());
        assert_eq!(
            RegistrationStatus::from_keys(&inspected(root, &vault)),
            RegistrationStatus {
                registered_keys: 1,
                pending_cleanup: 1,
                ..Default::default()
            }
        );
        assert_eq!(vault.values.borrow().len(), 2);
        vault.fail_delete.set(false);
        repair_pending_with(root, &vault).unwrap();
        repair_pending_with(root, &vault).unwrap();
        assert_eq!(vault.values.borrow().len(), 1);
        assert_eq!(inspected(root, &vault).len(), 1);
        unlock_with(root, 0, &vault, |path, _, _| {
            assert_eq!(path, fs::canonicalize(second).unwrap());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn failed_save_can_be_registered_again_without_manual_forget() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let vault = TestVault::default();
        let path = key(root);
        let save = || {
            remember_with(
                root,
                &path,
                None,
                Zeroizing::new("test-secret".into()),
                &vault,
                accept,
            )
        };
        vault.fail_set.set(true);
        assert!(save().is_err());
        assert!(has_registrations(root).unwrap());
        assert_eq!(registration_status(root).unwrap().pending_cleanup, 1);
        vault.fail_set.set(false);
        save().unwrap();
        let keys = inspected(root, &vault);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].state, RegistrationState::Active);
    }

    #[test]
    fn automatic_repair_does_not_delete_credentials_from_a_different_home() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let vault = TestVault::default();
        let path = key(a.path());
        remember_with(
            a.path(),
            &path,
            None,
            Zeroizing::new("test-secret".into()),
            &vault,
            accept,
        )
        .unwrap();
        vault.fail_delete.set(true);
        assert!(forget_with(a.path(), &path, &vault).is_err());
        vault.fail_delete.set(false);
        fs::rename(a.path().join("auth"), b.path().join("auth")).unwrap();
        assert!(repair_pending_with(b.path(), &vault).is_err());
        assert_eq!(vault.values.borrow().len(), 1);
        assert_eq!(registration_status(b.path()).unwrap().pending_cleanup, 1);
    }

    #[test]
    fn default_lifetime_stays_optional_through_registration_and_reload() {
        let root = tempfile::tempdir().unwrap();
        let key = key(root.path());
        let vault = TestVault::default();
        remember_with(
            root.path(),
            &key,
            None,
            Zeroizing::new("test-secret".into()),
            &vault,
            |_, lifetime, _| {
                assert_eq!(lifetime, None);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(inspected(root.path(), &vault)[0].lifetime_secs, None);
        unlock_with(root.path(), 0, &vault, |_, lifetime, _| {
            assert_eq!(lifetime, None);
            Ok(())
        })
        .unwrap();
        assert!(validate_lifetime(Some(0)).is_err());
        assert!(validate_lifetime(Some(86401)).is_err());
    }

    #[test]
    fn cancellation_after_keyring_write_never_enables_autoload() {
        let root = tempfile::tempdir().unwrap();
        let key = key(root.path());
        let vault = TestVault::default();
        let result = remember_with_cancellation(
            root.path(),
            &key,
            Some(28800),
            Zeroizing::new("sentinel".into()),
            &vault,
            accept,
            &|| !vault.values.borrow().is_empty(),
        );
        assert!(result.is_err());
        assert!(vault.values.borrow().is_empty());
        assert_eq!(registered_count(root.path()).unwrap(), 0);
    }

    #[test]
    fn cancelled_cleanup_failure_leaves_only_a_disabled_record() {
        let root = tempfile::tempdir().unwrap();
        let key = key(root.path());
        let vault = TestVault::default();
        vault.fail_delete.set(true);
        assert!(remember_with_cancellation(
            root.path(),
            &key,
            Some(28800),
            Zeroizing::new("sentinel".into()),
            &vault,
            accept,
            &|| !vault.values.borrow().is_empty(),
        )
        .is_err());
        let keys = registered_keys(root.path()).unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].state, RegistrationState::PendingCleanup);
    }

    #[test]
    fn registration_roundtrips_without_storing_the_secret_in_metadata() {
        let root = tempfile::tempdir().unwrap();
        let key = key(root.path());
        let vault = TestVault::default();
        remember_with(
            root.path(),
            &key,
            Some(3600),
            Zeroizing::new("never-write-this-secret".into()),
            &vault,
            accept,
        )
        .unwrap();
        assert_eq!(
            RegistrationStatus::from_keys(&inspected(root.path(), &vault)).registered_keys,
            1
        );
        assert!(!fs::read_to_string(registry_path(root.path()))
            .unwrap()
            .contains("never-write-this-secret"));
        unlock_with(root.path(), 0, &vault, |actual, ttl, secret| {
            assert_eq!(actual, fs::canonicalize(&key).unwrap());
            assert_eq!(ttl, Some(3600));
            assert_eq!(secret, "never-write-this-secret");
            Ok(())
        })
        .unwrap();
        vault.locked.set(true);
        assert!(unlock_with(root.path(), 0, &vault, |_, _, _| panic!(
            "locked vault must not start ssh-add"
        ))
        .is_err());
        vault.locked.set(false);
        fs::write(&key, "replacement key").unwrap();
        assert!(unlock_with(root.path(), 0, &vault, |_, _, _| panic!(
            "changed key must not load"
        ))
        .is_err());
        // A changed or deleted key still permits removal of its original registration.
        fs::remove_file(&key).unwrap();
        forget_with(
            root.path(),
            &fs::canonicalize(root.path()).unwrap().join("key"),
            &vault,
        )
        .unwrap();
        assert_eq!(registered_count(root.path()).unwrap(), 0);
        assert!(vault.values.borrow().is_empty());
    }
    #[test]
    fn uncertain_saves_and_failed_deletes_keep_a_disabled_cleanup_record() {
        let root = tempfile::tempdir().unwrap();
        let key = key(root.path());
        let vault = TestVault::default();
        vault.fail_set.set(true);
        assert!(remember_with(
            root.path(),
            &key,
            Some(60),
            Zeroizing::new("test-secret".into()),
            &vault,
            accept
        )
        .is_err());
        assert_eq!(registered_count(root.path()).unwrap(), 0);
        assert_eq!(read_registry(root.path()).unwrap().keys.len(), 1);
        vault.fail_delete.set(true);
        assert!(forget_with(root.path(), &key, &vault).is_err());
        assert_eq!(registered_count(root.path()).unwrap(), 0);
        vault.fail_delete.set(false);
        forget_with(root.path(), &key, &vault).unwrap();
        assert!(read_registry(root.path()).unwrap().keys.is_empty());
    }
    #[test]
    fn registrations_are_namespaced_and_invalid_inputs_never_reach_storage() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let key = key(a.path());
        let vault = TestVault::default();
        for root in [a.path(), b.path()] {
            remember_with(
                root,
                &key,
                Some(60),
                Zeroizing::new("test-secret".into()),
                &vault,
                accept,
            )
            .unwrap();
        }
        assert_eq!(vault.values.borrow().len(), 2);
        assert!(remember_with(
            a.path(),
            &key,
            Some(0),
            Zeroizing::new("test-secret".into()),
            &vault,
            accept
        )
        .is_err());
        assert!(remember_with(
            a.path(),
            &key,
            Some(60),
            Zeroizing::new("two\nlines".into()),
            &vault,
            accept
        )
        .is_err());
        assert!(remember_with(
            a.path(),
            &key,
            Some(60),
            Zeroizing::new("test-secret".into()),
            &vault,
            accept
        )
        .is_err());
        assert_eq!(vault.values.borrow().len(), 2);
    }
    #[test]
    fn moving_registration_metadata_does_not_grant_access_but_still_allows_cleanup() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let key = key(a.path());
        let vault = TestVault::default();
        remember_with(
            a.path(),
            &key,
            Some(60),
            Zeroizing::new("test-secret".into()),
            &vault,
            accept,
        )
        .unwrap();
        fs::rename(a.path().join("auth"), b.path().join("auth")).unwrap();
        assert!(unlock_with(b.path(), 0, &vault, |_, _, _| panic!(
            "a moved product home must not load credentials"
        ))
        .is_err());
        forget_with(b.path(), &key, &vault).unwrap();
        assert!(vault.values.borrow().is_empty());
    }

    #[test]
    fn an_empty_setup_is_side_effect_free_and_unknown_formats_fail_closed() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing");
        assert_eq!(
            unlock_registered(&missing, Path::new("nonexistent-worker")).unwrap(),
            0
        );
        assert!(!missing.exists());
        let _lock = lock(root.path()).unwrap();
        fs::write(registry_path(root.path()), r#"{"version":99,"keys":[]}"#).unwrap();
        assert!(registered_count(root.path()).is_err());
    }
}
