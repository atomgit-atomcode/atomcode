#[test]
fn official_build_probe_does_not_migrate_the_user_config() {
    let profile = tempfile::tempdir().unwrap();
    let config = profile.path().join("config.toml");
    let original = "language = \"zh-CN\"\n\n[web_search]\nprovider = \"exa\"\n";
    std::fs::write(&config, original).unwrap();

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_atomcode-daemon"))
        .arg("--check-official-build")
        .env("ATOMCODE_HOME", profile.path())
        .output()
        .unwrap();

    assert!(
        matches!(output.status.code(), Some(0 | 1)),
        "unexpected probe exit: {:?}",
        output.status
    );
    assert_eq!(std::fs::read_to_string(config).unwrap(), original);
}
