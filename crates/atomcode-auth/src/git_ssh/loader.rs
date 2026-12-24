use anyhow::{bail, Result};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(super) fn ssh_add() -> Result<PathBuf> {
    #[cfg(windows)]
    let candidates = vec![super::agent::system_directory()?.join("OpenSSH/ssh-add.exe")];
    #[cfg(not(windows))]
    let candidates = vec![
        PathBuf::from("/usr/bin/ssh-add"),
        PathBuf::from("/bin/ssh-add"),
    ];
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| anyhow::anyhow!("System OpenSSH ssh-add is unavailable"))
}

// No public API accepts an executable: only the fixed system OpenSSH binary
// receives the secret. No output, prompt text or secret is forwarded to callers.
pub(super) fn load(key: &Path, lifetime: Option<u32>, passphrase: &str) -> Result<()> {
    super::agent::verify(None)?;
    load_at(&ssh_add()?, key, lifetime, passphrase, None)
}

/// The passphrase handshake, decoded from ssh-add's terminal output.
///
/// ssh-add reads the passphrase with terminal echo OFF, so the secret is never
/// echoed back — a passphrase containing a handshake marker cannot be misread
/// as output ssh-add produced. The decoder therefore decides BOTH signals from
/// the output:
///   - *when to supply the passphrase*: the prompt (`Enter passphrase …: `);
///   - *whether it was rejected*: ssh-add does NOT exit on a wrong passphrase —
///     it prints `Bad passphrase, try again for <key>: ` and reads again (up to
///     3 times). Waiting for an exit code would hang until the 20s deadline and
///     report a misleading timeout, so a retry prompt is decoded as a rejection
///     and ends the load immediately.
///
/// The one real misread the old free-floating sniffing had was matching
/// `Bad passphrase` ANYWHERE in the output — including inside the key path or
/// key comment ssh-add prints in the prompt and the success line. A retry
/// prompt is anchored to the START OF A LINE and requires the trailing `: `, so
/// a path or comment containing those words (never at a line start ending in
/// `: `) cannot pose as a rejection.
#[derive(Default)]
struct Handshake {
    /// The passphrase has been supplied. Only output AFTER this point is
    /// scanned for a rejection, so a marker in ssh-add's initial prompt/banner
    /// (before we ever wrote) is never read as a verdict on our secret.
    fed: bool,
}

/// The handshake signal carried by ssh-add's output.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HandshakeSignal {
    /// ssh-add is waiting for the passphrase; supply it.
    Prompt,
    /// ssh-add asked for the passphrase again after our supply — it rejected
    /// the passphrase. End the load now (it would otherwise retry and hang).
    Rejected,
}

impl Handshake {
    /// Fold the accumulated output [`tail`] into the handshake state, returning
    /// the signal to act on once, or `None` while nothing is actionable.
    ///
    /// Before the passphrase is supplied, only the prompt is actionable (a
    /// rejection marker here is output we have not earned trust for). After it
    /// is supplied, only a LINE-START `Bad passphrase, try again` ending in `: `
    /// is a rejection — ssh-add's retry prompt, not a marker inside the key path
    /// or comment.
    fn observe(&mut self, tail: &[u8]) -> Option<HandshakeSignal> {
        // The start of the current (last, possibly incomplete) line — a local,
        // not a field: it is recomputed from `tail` on every call and never
        // carried across calls, so a field would be pseudo-state suggesting an
        // invariant that does not hold.
        let line_start = match tail.iter().rposition(|&b| b == b'\n') {
            Some(nl) => nl + 1,
            None => 0,
        };
        if !self.fed {
            if tail
                .windows(b"Enter passphrase".len())
                .any(|s| s == b"Enter passphrase")
                && tail.ends_with(b": ")
            {
                self.fed = true;
                return Some(HandshakeSignal::Prompt);
            }
            return None;
        }
        // After feeding: a retry prompt is ssh-add rejecting our passphrase.
        // Anchor to the line start so a `Bad passphrase` inside the key path or
        // comment (never at a line start ending in `: `) is not misread.
        if tail[line_start..].starts_with(b"Bad passphrase, try again") && tail.ends_with(b": ") {
            return Some(HandshakeSignal::Rejected);
        }
        None
    }
}

/// The load itself. Whom the key goes to is the caller's to have checked
/// ([`super::agent::verify`]).
fn load_at(
    program: &Path,
    key: &Path,
    lifetime: Option<u32>,
    passphrase: &str,
    socket: Option<&Path>,
) -> Result<()> {
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|_| anyhow::anyhow!("Cannot create a private SSH key-loading terminal"))?;
    let mut cmd = CommandBuilder::new(program);
    // No preload hooks, provider selectors, or inherited askpass helpers may
    // execute inside a process that receives a saved passphrase.
    cmd.env_clear();
    for name in [
        "HOME",
        "USERPROFILE",
        "TMPDIR",
        "TMP",
        "TEMP",
        "USER",
        "LOGNAME",
    ] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    #[cfg(unix)]
    {
        cmd.env("PATH", "/usr/bin:/bin");
        if let Some(value) = std::env::var_os("SSH_AUTH_SOCK") {
            cmd.env("SSH_AUTH_SOCK", value);
        }
    }
    #[cfg(windows)]
    {
        let system = super::agent::system_directory()?;
        cmd.env(
            "SystemRoot",
            system
                .parent()
                .ok_or_else(|| anyhow::anyhow!("Invalid system directory"))?,
        );
        cmd.env(
            "PATH",
            std::env::join_paths([system.join("OpenSSH"), system])
                .map_err(|_| anyhow::anyhow!("Invalid system path"))?,
        );
    }
    if let Some(lifetime) = lifetime {
        cmd.args(["-t", &lifetime.to_string()]);
    }
    cmd.arg(key);
    cmd.env("LC_ALL", "C");
    cmd.env("SSH_ASKPASS_REQUIRE", "never");
    cmd.env_remove("SSH_ASKPASS");
    cmd.env_remove("DISPLAY");
    if let Some(socket) = socket {
        cmd.env("SSH_AUTH_SOCK", socket);
    }
    let mut reader = pty
        .master
        .try_clone_reader()
        .map_err(|_| anyhow::anyhow!("Cannot read key-loading terminal"))?;
    let mut writer = pty
        .master
        .take_writer()
        .map_err(|_| anyhow::anyhow!("Cannot write key-loading terminal"))?;
    let mut child = pty
        .slave
        .spawn_command(cmd)
        .map_err(|_| anyhow::anyhow!("Cannot start system ssh-add"))?;
    let (tx, rx) = mpsc::channel::<HandshakeSignal>();
    std::thread::spawn(move || {
        let mut bytes = Zeroizing::new([0u8; 1024]);
        let mut tail = Zeroizing::new(Vec::new());
        // Handshake state lives in [`Handshake`]; see its docs for why the
        // prompt and the reject are kept apart.
        let mut handshake = Handshake::default();
        while let Ok(n) = reader.read(&mut *bytes) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&bytes[..n]);
            if let Some(signal) = handshake.observe(&tail) {
                let _ = tx.send(signal);
                tail.clear();
            }
            if tail.len() > 8192 {
                let keep = tail.len() - 4096;
                tail.drain(..keep);
            }
        }
    });
    // Start draining before closing the slave: macOS can wait for pending PTY
    // output while a process exits. Keep draining even after rejection/kill.
    drop(pty.slave);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut sent = false;
    let result = loop {
        // A success outranks any decoded signal. On a wrong passphrase ssh-add
        // does NOT exit (it retries), so the exit-code check alone would hang
        // until the deadline — the decoded [`HandshakeSignal::Rejected`] below
        // is what ends the load promptly with the true reason.
        match child.try_wait() {
            Ok(Some(status)) => {
                break if status.success() {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!(
                        "ssh-add rejected the key or could not reach the agent"
                    ))
                }
            }
            Err(_) => break Err(anyhow::anyhow!("Cannot inspect ssh-add completion")),
            _ => {}
        }
        match rx.try_recv() {
            Ok(HandshakeSignal::Prompt) if !sent => {
                sent = true;
                if writer
                    .write_all(passphrase.as_bytes())
                    .and_then(|_| writer.write_all(b"\n"))
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    break Err(anyhow::anyhow!("Cannot supply SSH passphrase"));
                }
            }
            // ssh-add asked for the passphrase again after our supply: it
            // rejected it. ssh-add would retry (and eventually hang), so end the
            // load now with the true reason.
            Ok(HandshakeSignal::Rejected) => {
                break Err(anyhow::anyhow!(
                    "SSH passphrase was rejected; no automatic retry"
                ))
            }
            // The prompt is emitted once per load; a repeat is noise.
            Ok(HandshakeSignal::Prompt) | Err(_) => {}
        }
        if Instant::now() >= deadline {
            break Err(anyhow::anyhow!("SSH key loading timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    drop(writer);
    drop(pty.master);
    result
}

pub(super) fn validate_passphrase(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 4096 || value.contains(['\r', '\n', '\0']) {
        bail!("Passphrase must be a nonempty single line of at most 4096 bytes");
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    struct Agent(std::process::Child);
    impl Drop for Agent {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    #[test]
    fn encrypted_key_loads_into_an_isolated_agent_and_bad_passphrases_fail() {
        let root = tempfile::tempdir().unwrap();
        let key = root.path().join("key");
        assert!(Command::new("/usr/bin/ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "test-only-secret", "-f"])
            .arg(&key)
            .status()
            .unwrap()
            .success());
        let socket = root.path().join("agent.sock");
        let _agent = Agent(
            Command::new("/usr/bin/ssh-agent")
                .args(["-D", "-a"])
                .arg(&socket)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !socket.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(socket.exists());
        let program = ssh_add().unwrap();
        // A wrong passphrase must fail PROMPTLY: ssh-add does not exit on it (it
        // retries), so a decoder that waits for the exit code would hang until
        // the 20s deadline and report a misleading timeout. Bound the wrong
        // attempt well under the deadline so a regression to that hang fails the
        // test instead of passing slowly.
        let wrong_start = Instant::now();
        let error = load_at(&program, &key, Some(60), "wrong-secret", Some(&socket))
            .expect_err("ssh-add must reject the wrong passphrase");
        assert!(
            error.to_string().contains("SSH passphrase was rejected"),
            "unexpected ssh-add failure: {error}"
        );
        assert!(
            wrong_start.elapsed() < Duration::from_secs(5),
            "a wrong passphrase must be rejected promptly, not hang to the deadline (took {:?})",
            wrong_start.elapsed()
        );
        load_at(&program, &key, Some(60), "test-only-secret", Some(&socket)).unwrap();
        load_at(&program, &key, None, "test-only-secret", Some(&socket)).unwrap();
        assert!(Command::new(program)
            .arg("-T")
            .arg(key.with_extension("pub"))
            .env("SSH_AUTH_SOCK", &socket)
            .status()
            .unwrap()
            .success());
    }
}

/// Regression for the SSH passphrase handshake (#1887 A3). ssh-add reads the
/// passphrase with terminal echo OFF, so the secret is never echoed back — the
/// decoder can act on both signals. It supplies the passphrase at the prompt and
/// treats ssh-add's retry prompt (`Bad passphrase, try again …: `) as a
/// rejection: ssh-add does NOT exit on a wrong passphrase, so waiting for an
/// exit code would hang until the deadline and report a misleading timeout. The
/// one misread the old free-floating sniffing had — matching `Bad passphrase`
/// anywhere, including inside the key path or comment — is closed by anchoring
/// the retry-prompt match to the START OF A LINE. These feed [`Handshake`] the
/// exact output sequences ssh-add produces. They exercise the decoder directly
/// rather than a live PTY, so they run on every platform and are verified
/// everywhere, not only on the Unix hosts that can spawn a real ssh-add.
#[cfg(test)]
mod handshake_tests {
    use super::{Handshake, HandshakeSignal};

    #[test]
    fn a_retry_prompt_after_the_feed_is_a_rejection() {
        // ssh-add asks, we write the secret, it rejects it and asks again with
        // a LINE-START retry prompt. That is the rejection — decoded now, not
        // deferred to an exit code that never comes (ssh-add retries instead).
        let mut h = Handshake::default();
        assert_eq!(
            h.observe(b"Enter passphrase for key '/id_rsa': "),
            Some(HandshakeSignal::Prompt)
        );
        assert_eq!(
            h.observe(b"\nBad passphrase, try again for /id_rsa: "),
            Some(HandshakeSignal::Rejected)
        );
    }

    #[test]
    fn a_marker_inside_the_key_path_or_comment_is_not_a_rejection() {
        // The misread the old sniffing had: `Bad passphrase` matched ANYWHERE,
        // so a key path or comment containing those words looked like a reject.
        // A retry prompt is anchored to the line start, so the same words inside
        // a path/comment (never at a line start ending in `: `) are not a
        // rejection.
        let mut h = Handshake::default();
        assert_eq!(
            h.observe(b"Enter passphrase for /keys/Bad passphrase notes/id_rsa: "),
            Some(HandshakeSignal::Prompt)
        );
        // The marker mid-line (inside a path/comment) is not a line-start retry.
        assert_eq!(
            h.observe(b"\nIdentity added: /keys/Bad passphrase notes/id_rsa"),
            None
        );
        // A line that merely CONTAINS the marker but does not start with it and
        // end with `: ` is not a rejection either.
        assert_eq!(h.observe(b"\nfoo Bad passphrase, try again bar\n"), None);
        // The discriminator the other two cases miss: a tail that DOES end with
        // `: ` but whose `Bad passphrase, try again` is NOT at the line start.
        // The old free-floating sniffing would reject this (the marker is present
        // and the tail ends with `: `); the line-start anchor does not. This is
        // the case that actually pins the anchor — without it the negative cases
        // above never satisfy the `ends_with(": ")` premise and would pass even
        // with no anchor at all.
        assert_eq!(
            h.observe(b"\nprompt for /keys/Bad passphrase, try again for key: "),
            None
        );
        // Conversely, a line that STARTS with the marker and ends with `: ` IS a
        // rejection (the positive anchor case), so the anchor is what separates
        // the two — not the `: ` suffix alone.
        let mut h2 = Handshake::default();
        assert_eq!(
            h2.observe(b"Enter passphrase for key: "),
            Some(HandshakeSignal::Prompt)
        );
        assert_eq!(
            h2.observe(b"\nBad passphrase, try again: "),
            Some(HandshakeSignal::Rejected)
        );
    }

    #[test]
    fn a_reject_marker_before_any_prompt_is_ignored() {
        // Before the passphrase is supplied, only the prompt is actionable — a
        // retry marker here is output we have not earned trust for (a banner, or
        // output preceding our write). It is not a verdict on our secret.
        let mut h = Handshake::default();
        assert_eq!(h.observe(b"Bad passphrase, try again for x: "), None);
        // The prompt still works afterwards.
        assert_eq!(
            h.observe(b"Enter passphrase: "),
            Some(HandshakeSignal::Prompt)
        );
    }

    #[test]
    fn the_prompt_is_supplied_once_and_a_repeat_does_not_retrigger() {
        let mut h = Handshake::default();
        assert_eq!(
            h.observe(b"Enter passphrase for key: "),
            Some(HandshakeSignal::Prompt)
        );
        // The negative case must SATISFY the prompt shape ("Enter passphrase" +
        // trailing ": ") — otherwise it returns None even with no `fed` guard at
        // all and pins nothing. This one does: a second, prompt-shaped output
        // must not re-trigger the feed, which only the `fed` guard prevents.
        assert_eq!(h.observe(b"Enter passphrase for key: "), None);
    }
}
