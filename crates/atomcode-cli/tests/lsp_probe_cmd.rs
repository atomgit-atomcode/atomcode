//! `atomcode lsp probe` through the real program.

use std::process::Command;

/// Issue #1942: the command people debug a language server with says which of
/// its options nothing reads, away from the JSON on stdout.
#[test]
fn a_probe_names_a_misspelled_server_option_on_stderr() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    std::fs::write(
        &config,
        "[lsp]\nenabled = false\n[lsp.servers.rs]\ncommand = \"rust-analyzer\"\nretry_atempts = 31337\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_atomcode"))
        .args(["--lang", "en", "--config"])
        .arg(&config)
        .args(["lsp", "probe", "--file", "main.rs"])
        .current_dir(home.path())
        .env("ATOMCODE_HOME", home.path())
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("ATOMCODE_OFFLINE", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let told = "[lsp.servers.rs] has no option retry_atempts, so it was ignored; \
                did you mean retry_attempts?";
    assert!(stderr.contains(told), "{stderr}");
    assert!(!stderr.contains("31337"), "no value: {stderr}");
    assert!(output.stdout.is_empty(), "stdout is for the answer");
}
