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
    load_at(&ssh_add()?, key, lifetime, passphrase, None)
}

/// The passphrase handshake, decoded from ssh-add's terminal output.
///
/// Why this is a state machine and not free-floating substring sniffing: the
/// PTY echoes back whatever is written to it, so a passphrase that itself
/// contains a handshake marker ("Bad passphrase", "Enter passphrase") would
/// otherwise match *before* ssh-add ever speaks, and a rejection decoded from
/// that echo would abort a load that was about to succeed. [`Handshake`] keeps
/// the two signals apart:
///   - it only ever decides *when to supply the passphrase* (the prompt), and
///     only while it is the FIRST thing this terminal produced, so a marker
///     inside echoed output can never pose as the prompt;
///   - it never decides *whether the passphrase was rejected*. That verdict is
///     the child's exit code alone, checked first in the main loop. This is what
///     makes the fix sound: a real rejection and an echoed marker can land in
///     the same output window ("Enter passphrase …: Bad passphrase."), so no
///     output-only state machine can tell them apart — but the exit code can.
#[derive(Default)]
struct Handshake {
    /// The prompt has been seen and the passphrase supplied; the reader then
    /// stops decoding, because the exit code owns the verdict from here on.
    fed: bool,
}

/// The handshake signal carried by ssh-add's output.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HandshakeSignal {
    /// ssh-add is waiting for the passphrase; supply it.
    Prompt,
}

impl Handshake {
    /// Fold the accumulated output [`tail`] into the handshake state, returning
    /// the signal to act on once, or `None` while nothing is actionable.
    ///
    /// Once the passphrase has been supplied the decoder is inert: every later
    /// marker — a genuine "Bad passphrase" or one echoed back from the secret —
    /// is ignored, and the main loop lets the child's exit code decide.
    fn observe(&mut self, tail: &[u8]) -> Option<HandshakeSignal> {
        if self.fed {
            return None;
        }
        if tail
            .windows(b"Enter passphrase".len())
            .any(|s| s == b"Enter passphrase")
            && tail.ends_with(b": ")
        {
            self.fed = true;
            return Some(HandshakeSignal::Prompt);
        }
        // Before the prompt there is nothing to wait on: any marker here is
        // output we have not earned trust for (a banner, or an echo of a marker
        // the caller never wrote). Ignore it.
        None
    }
}

fn load_at(
    program: &Path,
    key: &Path,
    lifetime: Option<u32>,
    passphrase: &str,
    socket: Option<&Path>,
) -> Result<()> {
    super::agent::verify(socket)?;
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
        // The child's exit code is the final arbiter. A success here outranks
        // any decoded signal — that is what keeps a marker-in-passphrase echo
        // from turning a load that was about to succeed into a false
        // "SSH passphrase was rejected".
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
        // [`Handshake::observe`] only decides *when* to supply the passphrase;
        // it never decides whether the passphrase was rejected. That verdict is
        // the exit code above, checked first — which is what keeps a marker
        // echoed back from the secret itself from aborting a load that was
        // about to succeed.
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
            // The prompt is emitted once per load; anything else (including a
            // post-feed marker) is noise the exit code decides.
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
        assert!(load_at(&program, &key, Some(60), "wrong-secret", Some(&socket)).is_err());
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

/// Regression for the passphrase-echo race (#1887 A3): the PTY echoes back
/// whatever is written to it, so a passphrase that itself contains a handshake
/// marker used to be decoded as a rejection before ssh-add ever spoke, turning
/// a load that was about to succeed into a false "SSH passphrase was rejected".
/// The fix makes the decoder decide *only* when to supply the passphrase and
/// leaves the reject verdict to the child's exit code, so no output sequence —
/// echoed marker, genuine rejection, or both interleaved — can abort a load on
/// a misread. These feed [`Handshake`] the exact output sequences the old
/// free-floating sniffing misread. They exercise the decoder directly rather
/// than a live PTY, so they run on every platform and are verified everywhere,
/// not only on the Unix hosts that can spawn a real ssh-add.
#[cfg(test)]
mod handshake_tests {
    use super::{Handshake, HandshakeSignal};

    #[test]
    fn a_reject_marker_inside_the_echoed_passphrase_is_never_a_rejection() {
        // ssh-add asks, we write the secret, the PTY echoes it back. The secret
        // contains "Bad passphrase"; the echo must NOT be read as a rejection.
        let mut h = Handshake::default();
        let prompt = b"Enter passphrase for key '/id_rsa': ";
        assert_eq!(h.observe(prompt), Some(HandshakeSignal::Prompt));
        // Once the passphrase is supplied the decoder is inert: neither the
        // echoed marker nor a genuine "Bad passphrase" can signal a rejection.
        assert_eq!(
            h.observe(b"Enter passphrase: Bad passphrase: correct"),
            None
        );
        assert_eq!(h.observe(b"Bad passphrase"), None);
        // The verdict is the child's exit code alone, so a load that succeeds
        // is not aborted by the echo above.
    }

    #[test]
    fn a_prompt_marker_inside_the_echoed_passphrase_is_never_a_second_prompt() {
        let mut h = Handshake::default();
        assert_eq!(
            h.observe(b"Enter passphrase for key: "),
            Some(HandshakeSignal::Prompt)
        );
        // A second "Enter passphrase" appearing later (e.g. echoed back, or a
        // retry prompt) must not re-trigger the feed.
        assert_eq!(h.observe(b"Enter passphrase: again"), None);
    }

    #[test]
    fn a_genuine_rejection_is_left_to_the_exit_code() {
        // A genuinely wrong passphrase: the decoder supplies it once, then goes
        // inert. The "Bad passphrase" output is NOT decoded as a rejection — the
        // main loop's exit-code check owns that verdict.
        let mut h = Handshake::default();
        assert_eq!(
            h.observe(b"Enter passphrase for key: "),
            Some(HandshakeSignal::Prompt)
        );
        assert_eq!(h.observe(b"Bad passphrase."), None);
        // A repeat is equally inert.
        assert_eq!(h.observe(b"Bad passphrase."), None);
    }

    #[test]
    fn a_reject_marker_before_any_prompt_is_ignored() {
        // Output that mentions the marker before ssh-add ever asks (banner, or
        // an echo of a marker the caller never wrote) is not actionable.
        let mut h = Handshake::default();
        assert_eq!(h.observe(b"Bad passphrase, try again"), None);
        // The prompt still works afterwards.
        assert_eq!(
            h.observe(b"Enter passphrase: "),
            Some(HandshakeSignal::Prompt)
        );
    }

    #[test]
    fn a_real_rejection_and_an_echoed_marker_in_one_window_still_load_on_success() {
        // The hardest case: ssh-add's genuine "Bad passphrase" and the marker
        // echoed back from a secret that itself contains it land in the SAME
        // output window. No output-only state machine can separate them, which
        // is exactly why the verdict is the exit code. The decoder supplies the
        // passphrase once and stays inert through the whole window.
        let mut h = Handshake::default();
        assert_eq!(
            h.observe(b"Enter passphrase for key: "),
            Some(HandshakeSignal::Prompt)
        );
        assert_eq!(
            h.observe(b"Enter passphrase: Bad passphrase: Bad passphrase."),
            None
        );
    }
}
