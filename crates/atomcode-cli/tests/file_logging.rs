//! File diagnostics must stay best-effort even when stderr is on the same full disk.

fn run_version(command: &mut assert_cmd::Command, home: &std::path::Path) {
    command
        .current_dir(home)
        .env("HOME", home)
        .env("ATOMCODE_HOME", home)
        .env("ATOMCODE_OFFLINE", "1")
        .env("ATOMCODE_TELEMETRY", "0")
        .env("RUST_LOG", "info")
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .success()
        .stdout(predicates::str::contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn startup_writes_traces_to_a_writable_log() {
    let home = tempfile::tempdir().unwrap();
    let mut command = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"));
    run_version(command.arg("--version"), home.path());
    let log = std::fs::read_to_string(home.path().join("logs/atomcode.log")).unwrap();
    assert!(log.contains("running atomcode build"), "{log}");
}

#[cfg(unix)]
#[test]
fn a_failed_trace_write_cannot_panic_on_redirected_stderr() {
    let home = tempfile::tempdir().unwrap();
    // Limit only the child. Ignoring SIGXFSZ makes regular file writes return
    // errors while the stdout pipe still carries the version to the parent.
    let mut command = assert_cmd::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(r#"trap '' XFSZ && ulimit -f 0 && exec "$1" --version 2>stderr.log"#)
        .arg("sh")
        .arg(env!("CARGO_BIN_EXE_atomcode"));
    run_version(&mut command, home.path());
    let log = home.path().join("logs/atomcode.log");
    assert_eq!(std::fs::metadata(log).unwrap().len(), 0);
}
