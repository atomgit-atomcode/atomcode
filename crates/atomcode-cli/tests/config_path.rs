//! Explicit configuration errors must precede provider startup on headless and ACP entry points.
#[test]
fn missing_explicit_config_is_reported_by_headless_and_acp() {
    for acp in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.toml");
        let mut command = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"));
        command
            .env("ATOMCODE_HOME", dir.path().join("state"))
            .env_remove("ATOMCODE_SEED_CONFIG")
            .arg("--config")
            .arg(&missing)
            .timeout(std::time::Duration::from_secs(10));
        if acp {
            command.arg("acp");
        } else {
            command.args(["-p", "hi"]);
        }
        let output = command.assert().code(1).get_output().clone();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("config file not found: {}", missing.display())),
            "{stderr}"
        );
        assert!(!stderr.contains("relative URL without a base"), "{stderr}");
        assert!(
            output.stdout.is_empty(),
            "a startup error must not enter the ACP protocol"
        );
    }
}

#[tokio::test]
async fn acp_sessions_read_the_current_model_catalog_in_both_protocols() {
    use serde_json::{json, Value};
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    const FIRST_MODEL: &str = r#"
default_model = "first"
[provider_accounts.local]
provider = "openai"
base_url = "http://127.0.0.1:1/v1"
api_key = "fixture"
[models.first]
account = "local"
model = "first-model"
"#;
    const SECOND_MODEL: &str = r#"
[models.second]
account = "local"
model = "second-model"
"#;

    for version in [1, 2] {
        tokio::time::timeout(Duration::from_secs(20), async {
            let dir = tempfile::tempdir().unwrap();
            let config = dir.path().join("config.toml");
            std::fs::write(&config, FIRST_MODEL).unwrap();
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_atomcode"))
                .current_dir(dir.path())
                .env("ATOMCODE_HOME", dir.path().join("state"))
                .env("ATOMCODE_TELEMETRY", "0")
                .env_remove("ATOMCODE_SEED_CONFIG")
                .arg("--config")
                .arg(&config)
                .arg("acp")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut input = child.stdin.take().unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut request = async |id, method: &str, params: Value| {
                let line = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
                input
                    .write_all(format!("{line}\n").as_bytes())
                    .await
                    .unwrap();
                loop {
                    let line = output.next_line().await.unwrap().expect("ACP stdout ended");
                    let message: Value = serde_json::from_str(&line).unwrap();
                    if message["id"] == id && message.get("method").is_none() {
                        break message;
                    }
                }
            };
            let params = if version == 2 {
                json!({"protocolVersion":2,"info":{"name":"config-fixture","version":"1"},"capabilities":{}})
            } else {
                json!({"protocolVersion":1})
            };
            let initialized = request(1, "initialize", params).await;
            assert_eq!(
                initialized["result"]["protocolVersion"], version,
                "{initialized}"
            );
            if !atomcode_auth::gateway_crypto::signer_available() {
                let methods = &initialized["result"]["authMethods"];
                assert!(methods.is_null() || methods.as_array().is_some_and(Vec::is_empty));
            }
            let new_session = || json!({"cwd":dir.path(),"mcpServers":[]});
            let first = request(2, "session/new", new_session()).await;
            let config_id = if version == 1 { "id" } else { "configId" };
            let model_option = |reply: Value| {
                reply["result"]["configOptions"]
                    .as_array()
                    .and_then(|options| options.iter().find(|option| option[config_id] == "model"))
                    .cloned()
                    .unwrap_or_else(|| panic!("model option missing: {reply}"))
            };
            assert_eq!(model_option(first)["options"][0]["value"], "first");

            std::fs::write(&config, "not valid [").unwrap();
            let invalid = request(3, "session/new", new_session()).await;
            assert_eq!(invalid["error"]["code"], -32603, "{invalid}");

            let updated =
                FIRST_MODEL.replace("default_model = \"first\"", "default_model = \"second\"");
            std::fs::write(&config, format!("{updated}{SECOND_MODEL}")).unwrap();
            let second = model_option(request(4, "session/new", new_session()).await);
            assert_eq!(second["currentValue"], "second");
            assert_eq!(
                second["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|option| option["value"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["first", "second"]
            );
            drop(input);
            assert!(child.wait().await.unwrap().success());
        })
        .await
        .unwrap_or_else(|_| panic!("ACP {version} model catalog test timed out"));
    }
}

#[test]
fn headless_required_approval_rejects_a_project_hook_without_a_user_hook() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(&config, "").unwrap();
    std::fs::write(
        dir.path().join(".hooks.json"),
        r#"{"hooks":{"guard":{"event":"PreToolUse","command":"exit 0","required_approval":true}}}"#,
    )
    .unwrap();
    assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"))
        .current_dir(dir.path())
        .env("ATOMCODE_HOME", dir.path().join("state"))
        .env_remove("ATOMCODE_SEED_CONFIG")
        .arg("--config")
        .arg(config)
        .args(["--require-approval-hook", "--ephemeral", "-p", "hi"])
        .timeout(std::time::Duration::from_secs(10))
        .assert()
        .code(1)
        .stderr(predicates::str::contains("coding runtime prepare failed"))
        .stderr(predicates::str::contains(
            "--require-approval-hook requires",
        ));
}
