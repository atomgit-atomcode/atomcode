use serde_json::{json, Value};
use std::path::Path;

fn command(home: &Path) -> assert_cmd::Command {
    let mut cmd = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"));
    cmd.env("ATOMCODE_HOME", home);
    cmd
}

fn report(home: &Path, args: &[&str]) -> Value {
    let result = command(home)
        .args(args)
        .arg("--json")
        .assert()
        .success()
        .stderr("");
    let stdout = &result.get_output().stdout;
    assert!(!String::from_utf8_lossy(stdout).contains("private"));
    let value: Value = serde_json::from_slice(stdout).unwrap();
    assert_eq!(value["schema_version"], 1);
    value
}

#[test]
fn unconfigured_queries_do_not_create_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("empty");
    assert_eq!(report(&home, &["model", "list"])["models"], json!([]));
    assert_eq!(
        report(&home, &["model", "current"]),
        json!({"schema_version":1,"model":null})
    );
    assert_eq!(report(&home, &["usage"]), report(&home, &["status"]));
    assert!(!home.exists());
}

#[test]
fn selection_ids_round_trip_without_exporting_secrets_or_rewriting_other_settings() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let path = home.join("config.toml");
    std::fs::write(
        &path,
        r#"# keep me
default_provider = "old"
[providers.old]
type = "openai"
model = "shared"
api_key = "private-old"
[provider_accounts.custom]
provider = "openai-compatible"
base_url = "https://private.example.invalid/v1"
api_key = "private-key"
[models."custom/b"]
account = "custom"
model = "shared"
reasoning_effort = "low"
context_window = 512000
"#,
    )
    .unwrap();
    let list = report(home, &["model", "list"]);
    assert_eq!(list["models"].as_array().unwrap().len(), 2);
    assert_eq!(list["models"][0]["id"], "custom/b");
    assert_eq!(report(home, &["model", "current"])["model"]["id"], "old");
    let set = report(home, &["model", "set", "custom/b"]);
    assert_eq!(set["model"]["reasoning_effort"], "low");
    assert_eq!(set["model"]["context_window"], 512000);
    assert_eq!(set["model"]["is_default"], true);
    assert_eq!(report(home, &["model", "current"]), set);
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.contains("# keep me") && after.contains("private-key"));
    command(home)
        .args(["model", "set", "shared", "--json"])
        .assert()
        .code(1)
        .stdout("");
    assert_eq!(std::fs::read_to_string(path).unwrap(), after);
}

#[test]
fn malformed_explicit_config_does_not_leak_source() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("other.toml");
    std::fs::write(&path, "api_key = 'private-secret").unwrap();
    for args in [&["model", "list"][..], &["model", "set", "x"]] {
        let output = command(temp.path())
            .arg("--config")
            .arg(&path)
            .args(args)
            .arg("--json")
            .assert()
            .code(1)
            .stdout("");
        assert!(!String::from_utf8_lossy(&output.get_output().stderr).contains("private-secret"));
    }
}

#[test]
fn set_will_not_write_a_config_that_current_cannot_read() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("config.toml");
    let source = "[providers.good]\ntype='openai'\nmodel='ok'\n[providers.bad]\nmodel=123\n";
    std::fs::write(&path, source).unwrap();
    command(temp.path())
        .args(["model", "set", "good", "--json"])
        .assert()
        .code(1)
        .stdout("");
    assert_eq!(std::fs::read_to_string(path).unwrap(), source);
}
