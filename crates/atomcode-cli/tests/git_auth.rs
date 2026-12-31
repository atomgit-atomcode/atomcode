//! Run the real CLI with fake local probes: never touch the developer's agent or credentials.
#![cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn probe_script(directory: &std::path::Path, name: &str, body: &str) {
    let path = directory.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn status_uses_only_local_probes_and_never_prints_probe_output_or_creates_a_profile() {
    let root = tempfile::tempdir().unwrap();
    let bins = root.path().join("bin");
    std::fs::create_dir(&bins).unwrap();
    probe_script(&bins, "ssh-add", "[ \"$#\" = 1 ] && [ \"$1\" = -l ] || exit 99\necho SECRET_KEY_IDENTITY\necho SECRET_AGENT_ERROR >&2\nexit 0");
    probe_script(&bins, "git", "[ \"$#\" = 4 ] && [ \"$1\" = config ] && [ \"$2\" = --name-only ] && [ \"$3\" = --get-regexp ] || exit 99\necho SECRET_HELPER_OUTPUT\necho SECRET_HELPER_ERROR >&2\nexit 0");
    let profile = root.path().join("profile");
    let output = assert_cmd::Command::cargo_bin("atomcode")
        .unwrap()
        .args(["git-auth", "status", "--json"])
        .current_dir(root.path())
        .env("PATH", &bins)
        .env("ATOMCODE_HOME", &profile)
        .env("LC_ALL", "en_US.UTF-8")
        .env("SSH_AUTH_SOCK", root.path().join("not-a-real-agent"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    assert!(output.stderr.is_empty(), "{:?}", output);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("SECRET"));
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["ssh_agent"], "identities_loaded");
    assert_eq!(value["credential_helper"], "setting_present");
    assert_eq!(value["remote_authentication_verified"], false);
    assert!(
        !profile.exists(),
        "a diagnostic must bypass startup side effects"
    );
}

#[test]
fn status_separates_unverifiable_and_pending_keys_and_never_repairs_on_read() {
    let root = tempfile::tempdir().unwrap();
    probe_script(root.path(), "git", "exit 1");
    probe_script(root.path(), "ssh-add", "exit 1");
    let profile = root.path().join("profile");
    std::fs::create_dir_all(profile.join("auth")).unwrap();
    let path = profile.join("auth/ssh-keys.json");
    // Foreign namespaces must fail before any access to the developer's keyring.
    let registry = r#"{"version":1,"keys":[
        {"path":"/PRIVATE_A","digest":"a","namespace":"other","lifetime_secs":null,"active":true},
        {"path":"/PRIVATE_B","digest":"b","namespace":"other","lifetime_secs":null,"active":false}
    ]}"#;
    std::fs::write(&path, registry).unwrap();
    let output = assert_cmd::Command::cargo_bin("atomcode")
        .unwrap()
        .args(["git-auth", "status", "--json"])
        .current_dir(root.path())
        .env("PATH", root.path())
        .env("ATOMCODE_HOME", &profile)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("PRIVATE"));
    let status: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(status["registered_keys"], 0);
    assert_eq!(status["pending_cleanup"], 1);
    assert_eq!(status["missing_credentials"], 0);
    assert_eq!(status["unavailable_credentials"], 1);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), registry);
    assert!(!profile.join("auth/ssh-keys.lock").exists());
}

#[test]
fn status_distinguishes_empty_and_unreachable_agents_and_missing_helpers() {
    let root = tempfile::tempdir().unwrap();
    probe_script(root.path(), "git", "exit 1");
    for (exit, expected) in [(1, "no_identities"), (2, "unavailable")] {
        probe_script(root.path(), "ssh-add", &format!("exit {exit}"));
        let output = assert_cmd::Command::cargo_bin("atomcode")
            .unwrap()
            .args(["git-auth", "status", "--json"])
            .current_dir(root.path())
            .env("PATH", root.path())
            .env("ATOMCODE_HOME", root.path().join("profile"))
            .env("LC_ALL", "en_US.UTF-8")
            .output()
            .unwrap();
        assert!(output.status.success());
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["ssh_agent"], expected);
        assert_eq!(value["credential_helper"], "no_setting");
    }
}

#[test]
fn remember_refuses_piped_secrets_and_unlock_without_registrations_is_side_effect_free() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let output = assert_cmd::Command::cargo_bin("atomcode")
        .unwrap()
        .args(["git-auth", "remember", "--key", "nonexistent-key"])
        .env("ATOMCODE_HOME", &profile)
        .env("LC_ALL", "en_US.UTF-8")
        .write_stdin("test-only-secret\n")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("test-only-secret"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("external terminal"));
    assert!(!profile.exists());
    let output = assert_cmd::Command::cargo_bin("atomcode")
        .unwrap()
        .args(["git-auth", "unlock"])
        .env("ATOMCODE_HOME", &profile)
        .env("LC_ALL", "en_US.UTF-8")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!profile.exists());
}

#[test]
fn an_invalid_worker_request_never_creates_a_profile_or_prints_credentials() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let output = assert_cmd::Command::cargo_bin("atomcode")
        .unwrap()
        .arg("__ssh-key-worker")
        .arg(&profile)
        .arg("0")
        .arg(std::process::id().to_string())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    assert!(!profile.exists());
}

/// One registered key, and an agent whose queue is full: a worker loading that
/// key is held in `connect`, which only Linux makes wait.
#[cfg(target_os = "linux")]
fn a_key_behind_a_full_agent() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::os::unix::net::UnixListener,
) {
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("auth")).unwrap();
    std::fs::write(
        root.path().join("auth/ssh-keys.json"),
        r#"{"version":1,"keys":[{"path":"/k","digest":"d","namespace":"n","lifetime_secs":null,"active":true}]}"#,
    )
    .unwrap();
    let socket = root.path().join("agent");
    let agent = UnixListener::bind(&socket).unwrap();
    // Fill the queue: the connection that has to wait stays behind, waiting.
    let (filled, progress) = std::sync::mpsc::channel();
    let path = socket.clone();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        while let Ok(stream) = UnixStream::connect(&path) {
            held.push(stream);
            let _ = filled.send(());
        }
    });
    while progress.recv_timeout(Duration::from_millis(500)).is_ok() {}
    (root, socket, agent)
}

/// A host can be gone before its worker has started. The parent the worker then
/// finds is not the one that asked for it, and it does nothing: the registry
/// here is held by an agent that never answers, so going on would hang.
#[cfg(target_os = "linux")]
#[test]
fn a_key_worker_whose_host_is_already_gone_ends_at_once() {
    use std::time::{Duration, Instant};
    let (root, socket, _agent) = a_key_behind_a_full_agent();
    let started = Instant::now();
    // This process is the parent, and not the host that is named.
    let status = std::process::Command::new(assert_cmd::cargo::cargo_bin("atomcode"))
        .arg("__ssh-key-worker")
        .arg(root.path())
        .args(["0", "1"])
        .env("SSH_AUTH_SOCK", &socket)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// A host that is killed runs none of its own cleanup, so the worker has to
/// notice by itself.
#[cfg(target_os = "linux")]
#[test]
fn a_key_worker_does_not_outlive_a_killed_host() {
    use std::io::BufRead;
    use std::time::{Duration, Instant};
    // Alive and not a zombie waiting for whoever adopted it.
    let running = |pid: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| !stat.rsplit(')').next().unwrap().starts_with(" Z"))
    };
    let (root, socket, _agent) = a_key_behind_a_full_agent();
    let mut host = std::process::Command::new("sh")
        .args(["-c", "\"$0\" __ssh-key-worker \"$1\" 0 $$ & echo $!; wait"])
        .arg(assert_cmd::cargo::cargo_bin("atomcode"))
        .arg(root.path())
        .env("SSH_AUTH_SOCK", &socket)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut worker = String::new();
    std::io::BufReader::new(host.stdout.take().unwrap())
        .read_line(&mut worker)
        .unwrap();
    let worker = worker.trim();
    std::thread::sleep(Duration::from_millis(500));
    assert!(running(worker), "the worker is held by its agent");

    host.kill().unwrap();
    host.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while running(worker) {
        assert!(Instant::now() < deadline, "the worker outlived its host");
        std::thread::sleep(Duration::from_millis(20));
    }
}
