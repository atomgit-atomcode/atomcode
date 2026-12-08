#[tokio::test]
async fn first_live_snapshot_uses_the_configured_auto_mode() {
    let profile = tempfile::tempdir().unwrap();
    let project = profile.path().join("project");
    std::fs::create_dir(&project).unwrap();
    // This integration test runs in its own process, with no other daemon.
    std::env::set_var("ATOMCODE_HOME", profile.path());
    std::fs::write(
        atomcode_config::Config::default_path(),
        r#"
default_provider = "local-test"

[permissions]
default_mode = "auto"

[providers.local-test]
type = "openai"
model = "test"
base_url = "http://127.0.0.1:1/v1"
api_key = "test"
"#,
    )
    .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(atomcode_daemon::run_server(atomcode_daemon::ServerOpts {
        host: addr.ip().to_string(),
        port: addr.port(),
        cli_override: atomcode_telemetry::CliOverride { disabled: true },
        idle_timeout_secs: 0,
        startup_mode: atomcode_telemetry::SessionMode::Webui,
        webui_tokens: None,
        working_dir_override: Some(project),
        quiet: true,
        prebound_listener: Some(listener),
        owner_shutdown: None,
        app_user_id: None,
        daemon_token_file: None,
    }));

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap();
    let mut live = client
        .get(format!("http://{addr}/live"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut buffer = Vec::new();
    let initial: serde_json::Value = loop {
        let chunk = live.chunk().await.unwrap().expect("initial SSE snapshot");
        buffer.extend_from_slice(&chunk);
        if let Some(end) = buffer.windows(2).position(|bytes| bytes == b"\n\n") {
            let event = std::str::from_utf8(&buffer[..end]).unwrap();
            let payload = event.strip_prefix("data: ").expect("initial data event");
            break serde_json::from_str(payload).unwrap();
        }
    };
    assert_eq!(initial["type"], "snapshot");
    assert_eq!(initial["mode"], "bypass");

    let displayed: serde_json::Value = client
        .get(format!("http://{addr}/approval_mode"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(displayed["mode"], "bypass");
    server.abort();
}
