use anyhow::{bail, Result};
use atomcode_config::i18n::{t, Msg};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CredentialPresence {
    Present,
    Missing,
}

pub(super) trait Vault {
    fn set(&self, account: &str, secret: &str) -> Result<()>;
    fn get(&self, account: &str) -> Result<Zeroizing<String>>;
    fn delete(&self, account: &str) -> Result<()>;
    /// Confirmed absence is `Ok(Missing)`; `Err` means the credential store
    /// could not be consulted (locked, unavailable, malformed output).
    fn probe(&self, account: &str) -> Result<CredentialPresence> {
        self.get(account).map(|_| CredentialPresence::Present)
    }
}
pub(super) struct SystemVault;
const SERVICE: &str = "ssh-agent-passphrase";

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
    fn delete(&self, account: &str) -> Result<()> {
        match keyring::Entry::new(SERVICE, account).and_then(|entry| entry.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => bail!(t(Msg::AuthDeleteSshPassphraseOsKeyring)),
        }
    }
    fn probe(&self, account: &str) -> Result<CredentialPresence> {
        // Status/list queries call probe in the live host, so it must not
        // change process-wide Keychain interaction policy on macOS.
        let entry = keyring::Entry::new(SERVICE, account)
            .map_err(|_| anyhow::anyhow!(t(Msg::AuthOsKeyringLockedUnavailableSavedPassphrase)))?;
        match entry.get_password() {
            Ok(_) => Ok(CredentialPresence::Present),
            Err(keyring::Error::NoEntry) => Ok(CredentialPresence::Missing),
            Err(_) => bail!(t(Msg::AuthOsKeyringLockedUnavailableSavedPassphrase)),
        }
    }
}

#[cfg(target_os = "linux")]
fn secret_tool(args: &[&str], input: Option<&str>) -> Result<Zeroizing<Vec<u8>>> {
    use std::{
        io::{Read, Write},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let program = ["/usr/bin/secret-tool", "/bin/secret-tool"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .ok_or_else(|| anyhow::anyhow!(t(Msg::AuthSecretServiceRequiresSystemLibsecretSecret)))?;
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
fn secret_tool_probe(account: &str) -> Result<CredentialPresence> {
    use std::{
        io::Read,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let program = ["/usr/bin/secret-tool", "/bin/secret-tool"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .ok_or_else(|| anyhow::anyhow!(t(Msg::AuthSecretServiceRequiresSystemLibsecretSecret)))?;
    let mut command = Command::new(program);
    command.env_clear().env("PATH", "/usr/bin:/bin");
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
        .args(["search", "--all", "service", SERVICE, "account", account])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| anyhow::anyhow!(t(Msg::AuthStartSystemSecretServiceClient)))?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Zeroizing::new(Vec::new());
        stdout.take(32769).read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.take(4096).read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status.success()),
            Err(_) => break None,
            _ => {}
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let bytes = stdout_reader
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| anyhow::anyhow!(t(Msg::AuthInvalidSecretServiceResponse)))?;
    let stderr = stderr_reader
        .join()
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    secret_tool_probe_outcome(status, &bytes, &stderr)
}

#[cfg(target_os = "linux")]
fn secret_tool_probe_outcome(
    status: Option<bool>,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<CredentialPresence> {
    match status {
        // A timeout or wait failure says nothing about whether the item
        // exists: the store could not answer, so keep it active.
        None => bail!(t(Msg::AuthSecretServiceUnavailableLockedReturnedInvalid)),
        Some(true) => {
            let text = std::str::from_utf8(stdout)
                .map_err(|_| anyhow::anyhow!(t(Msg::AuthInvalidSecretServiceResponse)))?;
            if text.lines().any(|line| line.starts_with("secret = ")) {
                Ok(CredentialPresence::Present)
            } else if text.trim().is_empty() {
                // `secret-tool search --all` exits 0 with no output when
                // nothing matches: that is a confirmed absence.
                Ok(CredentialPresence::Missing)
            } else {
                // Output without a secret line means the entry exists but is
                // locked, or the response is malformed; neither confirms absence.
                bail!(t(Msg::AuthSecretServiceItemLockedMissing))
            }
        }
        // `secret-tool search` exits non-zero with no diagnostics when there
        // is no matching item; any error text means the store could not answer.
        Some(false) if stderr.iter().all(u8::is_ascii_whitespace) => {
            Ok(CredentialPresence::Missing)
        }
        Some(false) => bail!(t(Msg::AuthSecretServiceUnavailableLockedReturnedInvalid)),
    }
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
    fn delete(&self, account: &str) -> Result<()> {
        secret_tool(&["clear", "service", SERVICE, "account", account], None)?;
        Ok(())
    }
    fn probe(&self, account: &str) -> Result<CredentialPresence> {
        secret_tool_probe(account)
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
    fn probe(&self, _: &str) -> Result<CredentialPresence> {
        bail!(t(Msg::AuthOsKeyringUnsupportedPlatform))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_probe_timeout_or_wait_failure_is_not_a_confirmed_missing_credential() {
        assert!(secret_tool_probe_outcome(None, b"", b"").is_err());
        assert_eq!(
            secret_tool_probe_outcome(Some(false), b"", b"").unwrap(),
            CredentialPresence::Missing
        );
        assert_eq!(
            secret_tool_probe_outcome(Some(false), b"", b"  \n").unwrap(),
            CredentialPresence::Missing
        );
        assert!(secret_tool_probe_outcome(Some(false), b"", b"store unavailable").is_err());
        assert_eq!(
            secret_tool_probe_outcome(Some(true), b"label = key\nsecret = pass\n", b"").unwrap(),
            CredentialPresence::Present
        );
        assert_eq!(
            secret_tool_probe_outcome(Some(true), b"", b"").unwrap(),
            CredentialPresence::Missing
        );
        assert_eq!(
            secret_tool_probe_outcome(Some(true), b"  \n", b"").unwrap(),
            CredentialPresence::Missing
        );
        assert!(secret_tool_probe_outcome(
            Some(true),
            b"[/org/freedesktop/secrets/collection/login/1]\nlabel = key\n",
            b""
        )
        .is_err());
        assert!(secret_tool_probe_outcome(Some(true), b"label = key\n", b"").is_err());
        assert!(secret_tool_probe_outcome(Some(true), b"\xff", b"").is_err());
    }
}
