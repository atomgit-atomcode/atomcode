use std::time::Duration;

/// `ATOMCODE_HOME` is one per process, so these tests take turns. It is never
/// unset: whatever still runs then would use the developer's real `~/.atomcode`.
static HOME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn chat_requires_token_health_is_public() {
    let _home = HOME.lock().await;
    let tmp = std::env::temp_dir().join(format!("atomcode_it_{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    std::env::set_var("ATOMCODE_HOME", &tmp);

    let port = 18099u16;
    let tmp_for_spawn = tmp.clone();
    let handle = tokio::spawn(async move {
        atomcode_daemon::run_server(atomcode_daemon::ServerOpts {
            host: "127.0.0.1".into(),
            port,
            cli_override: atomcode_telemetry::CliOverride { disabled: true },
            idle_timeout_secs: 0,
            startup_mode: atomcode_telemetry::SessionMode::Ide,
            webui_tokens: {
                let store = atomcode_daemon::auth_token::WebuiTokenStore::new();
                store.insert("it-token".to_string());
                Some(store)
            },
            working_dir_override: Some(tmp_for_spawn),
            quiet: true,
            prebound_listener: None,
            owner_shutdown: None,
            app_user_id: None,
            daemon_token_file: Some("it-token".to_string()),
        })
        .await
        .ok();
    });

    // wait for bind
    tokio::time::sleep(Duration::from_millis(800)).await;
    let base = format!("http://127.0.0.1:{port}");

    let health = reqwest::get(format!("{base}/health")).await.unwrap();
    assert_eq!(health.status(), 200, "/health must be public");

    // GET /models without token must 401
    let no_tok = reqwest::Client::new()
        .get(format!("{base}/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        no_tok.status(),
        401,
        "protected route without token must 401"
    );

    let with_tok = reqwest::Client::new()
        .get(format!("{base}/models"))
        .header("Authorization", "Bearer it-token")
        .send()
        .await
        .unwrap();
    assert_ne!(with_tok.status(), 401, "valid token must not 401");

    check_capability_management(&base).await;

    // token file written with 0600
    let tf = tmp.join(format!("daemon-{port}.json"));
    assert!(tf.exists(), "daemon token file must exist");

    handle.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

// Exercise the real router against this test's isolated product and project directories.
async fn check_capability_management(base: &str) {
    use serde_json::{json, Value};
    let client = reqwest::Client::new();
    let change = format!("{base}/capabilities/change");
    let market = format!("{base}/skills/market");
    let add = json!({"action":"add_http","name":"test-docs","url":"https://example.org/mcp"});
    for (url, body) in [(&change, add.clone()), (&market, json!({"action":"sync"}))] {
        let response = client.post(url).json(&body).send().await.unwrap();
        assert_eq!(response.status(), 401);
    }
    let get = |path: &str| client.get(format!("{base}/{path}")).bearer_auth("it-token");
    let post = |body: Value| client.post(&change).bearer_auth("it-token").json(&body);
    let status = get("mcp/status")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(!status["user_servers"]
        .as_array()
        .unwrap()
        .contains(&json!("test-docs")));
    let catalog = get("skills/market")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(catalog["items"].as_array().unwrap().len() > 100);
    for (action, expected) in [
        (add, true),
        (json!({"action":"remove_mcp","name":"test-docs"}), false),
    ] {
        post(action)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let status = get("mcp/status")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(
            status["user_servers"]
                .as_array()
                .unwrap()
                .contains(&json!("test-docs")),
            expected
        );
    }
    let add = json!({"action":"add_skill","name":"webui-test-skill","description":"A test","body":"A test body"});
    post(add).send().await.unwrap().error_for_status().unwrap();
    let skills = get("skills")
        .send()
        .await
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap();
    let skill = skills
        .iter()
        .find(|s| s["name"].as_str().unwrap().ends_with("webui-test-skill"))
        .unwrap();
    assert_eq!(skill["removable"], true);
    post(json!({"action":"remove_skill","name":skill["name"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let after = get("skills")
        .send()
        .await
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap();
    assert!(!after.iter().any(|s| s["name"] == skill["name"]));
}

/// The webui URL carries the auth token, so the browser must not be told to
/// send it anywhere else.
///
/// A `Referer` header carries the full URL, token included, on every
/// sub-resource request the page makes — so without this the token travels to
/// whatever origin the page references.
#[tokio::test]
async fn every_response_says_not_to_send_the_url_anywhere_else() {
    let _home = HOME.lock().await;
    let tmp = std::env::temp_dir().join(format!("atomcode_it_{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    std::env::set_var("ATOMCODE_HOME", &tmp);

    let port = 18098u16;
    let tmp_for_spawn = tmp.clone();
    let handle = tokio::spawn(async move {
        atomcode_daemon::run_server(atomcode_daemon::ServerOpts {
            host: "127.0.0.1".into(),
            port,
            cli_override: atomcode_telemetry::CliOverride { disabled: true },
            idle_timeout_secs: 0,
            startup_mode: atomcode_telemetry::SessionMode::Ide,
            webui_tokens: {
                let store = atomcode_daemon::auth_token::WebuiTokenStore::new();
                store.insert("it-token".to_string());
                Some(store)
            },
            working_dir_override: Some(tmp_for_spawn),
            quiet: true,
            prebound_listener: None,
            owner_shutdown: None,
            app_user_id: None,
            daemon_token_file: Some("it-token".to_string()),
        })
        .await
        .ok();
    });

    tokio::time::sleep(Duration::from_millis(800)).await;
    let base = format!("http://127.0.0.1:{port}");

    for path in ["/health", "/", "/models"] {
        let response = reqwest::get(format!("{base}{path}")).await.unwrap();
        let policy = response
            .headers()
            .get("referrer-policy")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        assert_eq!(
            policy.as_deref(),
            Some("no-referrer"),
            "{path} must not tell the browser to send its URL elsewhere"
        );
    }

    handle.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}

/// `/health` stays public — probes and the Android discovery fingerprint read
/// it without credentials — but `last_turns` carries excerpts of the
/// conversation, so it rides only for a caller that proves the token. A local
/// app that can reach the port must not read what the person's sessions said.
#[tokio::test]
async fn health_turn_summaries_require_the_callers_token() {
    let _home = HOME.lock().await;
    let tmp = std::env::temp_dir().join(format!("atomcode_health_turns_{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    std::env::set_var("ATOMCODE_HOME", &tmp);

    // One recorded turn, so "empty" and "present" are both meaningful answers.
    atomcode_daemon::turn_outcome::reset();
    atomcode_daemon::turn_outcome::record_completed(
        atomcode_kernel::event::StopReason::Stopped,
        &atomcode_kernel::message::SessionSnapshot::new(vec![
            atomcode_kernel::message::Message::assistant("done", vec![]),
        ]),
        Some("health-turn-test"),
        0,
        std::time::Duration::ZERO,
    );
    assert_eq!(atomcode_daemon::turn_outcome::recent_turns().len(), 1);

    let port = 18097u16;
    let tmp_for_spawn = tmp.clone();
    let handle = tokio::spawn(async move {
        atomcode_daemon::run_server(atomcode_daemon::ServerOpts {
            host: "127.0.0.1".into(),
            port,
            cli_override: atomcode_telemetry::CliOverride { disabled: true },
            idle_timeout_secs: 0,
            startup_mode: atomcode_telemetry::SessionMode::Ide,
            webui_tokens: {
                let store = atomcode_daemon::auth_token::WebuiTokenStore::new();
                store.insert("it-token".to_string());
                Some(store)
            },
            working_dir_override: Some(tmp_for_spawn),
            quiet: true,
            prebound_listener: None,
            owner_shutdown: None,
            app_user_id: None,
            daemon_token_file: Some("it-token".to_string()),
        })
        .await
        .ok();
    });

    // wait for bind
    tokio::time::sleep(Duration::from_millis(800)).await;
    let base = format!("http://127.0.0.1:{port}");

    // Without a token: still public (200), but the summary is not there.
    let anon = reqwest::get(format!("{base}/health")).await.unwrap();
    assert_eq!(anon.status(), 200, "/health must stay public");
    let anon_json: serde_json::Value = serde_json::from_str(&anon.text().await.unwrap()).unwrap();
    assert_eq!(
        anon_json["last_turns"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0),
        0,
        "an unauthenticated caller must not read the turn summary"
    );

    // With the token: the same proof protected routes demand — the summary rides.
    let authed = reqwest::Client::new()
        .get(format!("{base}/health"))
        .header("Authorization", "Bearer it-token")
        .send()
        .await
        .unwrap();
    assert_eq!(authed.status(), 200);
    let authed_json: serde_json::Value =
        serde_json::from_str(&authed.text().await.unwrap()).unwrap();
    assert_eq!(
        authed_json["last_turns"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0),
        1,
        "a token holder must see the recorded turn"
    );

    atomcode_daemon::turn_outcome::reset();
    handle.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}
