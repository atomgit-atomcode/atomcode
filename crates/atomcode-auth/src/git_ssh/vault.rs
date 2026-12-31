use anyhow::{bail, Result};
use atomcode_config::i18n::{t, Msg};
use zeroize::Zeroizing;

pub(super) trait Vault {
    fn set(&self, account: &str, secret: &str) -> Result<()>;
    fn get(&self, account: &str) -> Result<Zeroizing<String>>;
    // Only probed inside the isolated worker. Backends without a distinct
    // not-found result must report uncertainty, never infer deletion.
    fn contains(&self, account: &str) -> Result<bool> {
        self.get(account).map(|_| true)
    }
    fn delete(&self, account: &str) -> Result<()>;
}
pub(super) struct SystemVault;
const SERVICE: &str = "ssh-agent-passphrase";

#[cfg(target_os = "macos")]
fn keychain_contains(account: &str) -> Result<bool> {
    use security_framework::{
        item::{ItemClass, ItemSearchOptions},
        os::macos::keychain::{SecKeychain, SecPreferencesDomain},
    };
    let keychain = SecKeychain::default_for_domain(SecPreferencesDomain::User)?;
    // SecItemCopyMatching without a return-data flag only tests existence.
    match ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .keychains(&[keychain])
        .service(SERVICE)
        .account(account)
        .search()
    {
        Ok(_) => Ok(true),
        Err(e) if e.code() == -25300 => Ok(false), // errSecItemNotFound
        Err(e) => Err(e.into()),
    }
}

#[cfg(any(target_os = "macos", windows))]
impl Vault for SystemVault {
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        keyring::Entry::new(SERVICE, account)
            .and_then(|entry| entry.set_password(secret))
            .map_err(|_| anyhow::anyhow!(t(Msg::AuthSaveSshPassphraseOsKeyring)))
    }
    fn get(&self, account: &str) -> Result<Zeroizing<String>> {
        // Only called in the isolated worker, never in the live host. This API
        // changes process-wide Keychain interaction policy on macOS.
        #[cfg(target_os = "macos")]
        let _no_ui =
            security_framework::os::macos::keychain::SecKeychain::disable_user_interaction()
                .map_err(|_| anyhow::anyhow!(t(Msg::AuthDisableKeyringInteraction)))?;
        keyring::Entry::new(SERVICE, account)
            .and_then(|entry| entry.get_password())
            .map(Zeroizing::new)
            .map_err(|_| anyhow::anyhow!(t(Msg::AuthOsKeyringLockedUnavailableSavedPassphrase)))
    }
    #[cfg(target_os = "macos")]
    fn contains(&self, account: &str) -> Result<bool> {
        let _no_ui =
            security_framework::os::macos::keychain::SecKeychain::disable_user_interaction()?;
        keychain_contains(account)
    }

    #[cfg(windows)]
    fn contains(&self, account: &str) -> Result<bool> {
        match keyring::Entry::new(SERVICE, account).and_then(|entry| entry.get_attributes()) {
            Ok(_) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(_) => bail!(t(Msg::AuthOsKeyringLockedUnavailableSavedPassphrase)),
        }
    }

    fn delete(&self, account: &str) -> Result<()> {
        match keyring::Entry::new(SERVICE, account).and_then(|entry| entry.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(_) => bail!(t(Msg::AuthDeleteSshPassphraseOsKeyring)),
        }
        // The macOS keyring backend discards SecKeychainItemDelete's status.
        // Keep the cleanup record unless absence can actually be confirmed.
        #[cfg(target_os = "macos")]
        if !matches!(keychain_contains(account), Ok(false)) {
            bail!(t(Msg::AuthDeleteSshPassphraseOsKeyring));
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn secret_tool(args: &[&str], input: Option<&str>) -> Result<Zeroizing<Vec<u8>>> {
    let program = ["/usr/bin/secret-tool", "/bin/secret-tool"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .ok_or_else(|| anyhow::anyhow!(t(Msg::AuthSecretServiceRequiresSystemLibsecretSecret)))?;
    run_client(program, args, input)
}

// secret-tool cannot distinguish an absent item from a locked one. When
// available, ask Secret Service for both lists without requesting any secrets.
// Only a positive, unambiguous empty reply can confirm absence.
#[cfg(target_os = "linux")]
fn confirmed_missing(account: &str) -> bool {
    let Some(program) = ["/usr/bin/gdbus", "/bin/gdbus"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
    else {
        return false;
    };
    // The account is the hex digest of the registration, never user text.
    let attributes = format!("{{'service': '{SERVICE}', 'account': '{account}'}}");
    let result = run_client(
        program,
        &[
            "call",
            "--session",
            "--dest",
            "org.freedesktop.secrets",
            "--object-path",
            "/org/freedesktop/secrets",
            "--method",
            "org.freedesktop.Secret.Service.SearchItems",
            &attributes,
        ],
        None,
    );
    result.is_ok_and(|reply| reply.trim_ascii() == b"(@ao [], @ao [])")
}

#[cfg(target_os = "linux")]
fn run_client(program: &str, args: &[&str], input: Option<&str>) -> Result<Zeroizing<Vec<u8>>> {
    use std::{
        io::{Read, Write},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let mut command = Command::new(program);
    command.env_clear().env("PATH", "/usr/bin:/bin");
    // Preserve the user's OS credential-store session, not loader/module hooks.
    for name in [
        "HOME",
        "USER",
        "LOGNAME",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_RUNTIME_DIR",
        "XDG_CURRENT_DESKTOP",
        "DISPLAY",
        "WAYLAND_DISPLAY",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut child = command
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow::anyhow!(t(Msg::AuthStartSystemSecretServiceClient)))?;
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = Zeroizing::new(Vec::new());
        stdout
            .by_ref()
            .take(32769)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    if let Some(input) = input {
        if child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            bail!(t(Msg::AuthProvidePassphraseSecretService));
        }
    } else {
        drop(child.stdin.take());
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Err(_) => break false,
            _ => {}
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let bytes = reader
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| anyhow::anyhow!(t(Msg::AuthInvalidSecretServiceResponse)))?;
    if !success || bytes.len() > 32768 {
        bail!(t(Msg::AuthSecretServiceUnavailableLockedReturnedInvalid));
    }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
impl Vault for SystemVault {
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        secret_tool(
            &[
                "store",
                "--label=SSH agent key passphrase",
                "service",
                SERVICE,
                "account",
                account,
            ],
            Some(secret),
        )?;
        Ok(())
    }
    fn get(&self, account: &str) -> Result<Zeroizing<String>> {
        // Unlike lookup, search without --unlock never requests unlocking a
        // locked item. No output is exposed outside this worker.
        let bytes = secret_tool(
            &["search", "--all", "service", SERVICE, "account", account],
            None,
        )?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| anyhow::anyhow!(t(Msg::AuthInvalidStoredPassphrase)))?;
        let mut values = text
            .lines()
            .filter_map(|line| line.strip_prefix("secret = "));
        let value = values
            .next()
            .ok_or_else(|| anyhow::anyhow!(t(Msg::AuthSecretServiceItemLockedMissing)))?;
        if values.next().is_some() {
            bail!(t(Msg::AuthAmbiguousSecretServiceEntries));
        }
        Ok(Zeroizing::new(value.to_owned()))
    }
    fn contains(&self, account: &str) -> Result<bool> {
        match self.get(account) {
            Ok(_) => Ok(true),
            Err(_) if confirmed_missing(account) => Ok(false),
            Err(e) => Err(e),
        }
    }
    fn delete(&self, account: &str) -> Result<()> {
        match secret_tool(&["clear", "service", SERVICE, "account", account], None) {
            Ok(_) => Ok(()),
            Err(_) if confirmed_missing(account) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
impl Vault for SystemVault {
    fn set(&self, _: &str, _: &str) -> Result<()> {
        bail!(t(Msg::AuthOsKeyringUnsupportedPlatform))
    }
    fn get(&self, _: &str) -> Result<Zeroizing<String>> {
        bail!(t(Msg::AuthOsKeyringUnsupportedPlatform))
    }
    fn delete(&self, _: &str) -> Result<()> {
        bail!(t(Msg::AuthOsKeyringUnsupportedPlatform))
    }
}
