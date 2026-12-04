use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn fixture_auth(home: &Path) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(
        home.join("auth.toml"),
        r#"access_token = "fixture-secret"
token_type = "Bearer"
created_at = 1
[user]
id = "fixture-id"
username = "fixture-user"
"#,
    )
    .unwrap();
}

#[test]
fn signed_out_status_writes_one_json_document_without_initializing_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("state");
    let assertion = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"))
        .env("ATOMCODE_HOME", &home)
        .args(["status", "--json"])
        .assert()
        .success()
        .stderr("");
    assert_eq!(
        serde_json::from_slice::<Value>(&assertion.get_output().stdout).unwrap(),
        json!({
            "schema_version": 1, "version": env!("CARGO_PKG_VERSION"),
            "authenticated": false, "codingplan_status": "not_authenticated",
            "codingplan": null
        })
    );
    assert!(!home.exists());
}

#[test]
fn offline_status_does_not_query_codingplan() {
    let temp = tempfile::tempdir().unwrap();
    fixture_auth(temp.path());
    std::fs::write(temp.path().join("config.toml"), "offline_mode = 'on'").unwrap();
    let assertion = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"))
        .env("ATOMCODE_HOME", temp.path())
        .env_remove("ATOMCODE_OFFLINE")
        .args(["status", "--json"])
        .assert()
        .success()
        .stderr("");
    let status: Value = serde_json::from_slice(&assertion.get_output().stdout).unwrap();
    assert_eq!(status["authenticated"], true);
    assert_eq!(status["codingplan_status"], "offline");
    assert!(status["codingplan"].is_null());
}

async fn reply(listener: &TcpListener, route: &str, code: &str, body: Value) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line.trim_end(), format!("GET {route} HTTP/1.1"));
    loop {
        line.clear();
        let read = reader.read_line(&mut line).await.unwrap();
        if read == 0 || line == "\r\n" {
            break;
        }
    }
    let body = body.to_string();
    socket.write_all(format!(
        "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ).as_bytes()).await.unwrap();
}

fn online_command(home: &Path, listener: &TcpListener) -> tokio::process::Command {
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_atomcode"));
    command
        .env("ATOMCODE_HOME", home)
        .env("ATOMCODE_OFFLINE", "0")
        .env("ATOMCODE_CODINGPLAN_API_BASE", endpoint)
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .kill_on_drop(true)
        .args(["status", "--json"]);
    command
}

#[tokio::test]
async fn quota_and_models_are_projected_without_credentials() {
    let temp = tempfile::tempdir().unwrap();
    fixture_auth(temp.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut command = online_command(temp.path(), &listener);
    let output = tokio::time::timeout(Duration::from_secs(20), async {
        let (output, ()) = tokio::join!(command.output(), async {
            reply(&listener, "/coding-plan/status-v2", "200 OK", json!({
                "codingplan_free": {"plan_name": "CodingPlan Pro", "expires_at": "2030-01-01"},
                "rate_limit_windows": [
                    {"show_enable": 1, "window_hours": 720, "usage_percent": 4},
                    {"show_enable": 1, "window_hours": 5, "calls_used": 42, "call_limit": 100,
                     "reset_at": "2030-01-01T10:00:00+08:00"},
                    {"show_enable": 0, "window_hours": 2, "usage_percent": 99}
                ]
            })).await;
            reply(&listener, "/coding-plan/models-v3?plan_type=Pro", "200 OK", json!([
                {"display_model_name": "glm-5.2", "plan_available": true, "api_key": "server-secret"},
                {"display_model_name": "locked", "plan_available": false}
            ])).await;
        });
        output.unwrap()
    })
    .await
    .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("fixture-secret") && !stdout.contains("server-secret"));
    let status: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(status["authenticated"], true);
    assert_eq!(status["codingplan_status"], "available");
    let plan = &status["codingplan"];
    assert_eq!(plan["plan"], "CodingPlan Pro");
    assert_eq!(plan["expires_at"], "2030-01-01");
    assert_eq!(
        plan["usage_window"],
        json!({
            "metric": "calls", "window_hours": 5, "used_percent": 42.0,
            "resets_at": "2030-01-01T10:00:00+08:00", "quota_exhausted": false
        })
    );
    assert_eq!(plan["usage_windows"].as_array().unwrap().len(), 2);
    assert_eq!(plan["models"], json!(["glm-5.2"]));
}

#[tokio::test]
async fn model_lookup_failure_preserves_the_quota_report() {
    let temp = tempfile::tempdir().unwrap();
    fixture_auth(temp.path());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut command = online_command(temp.path(), &listener);
    let output = tokio::time::timeout(Duration::from_secs(20), async {
        let (output, ()) = tokio::join!(command.output(), async {
            reply(
                &listener,
                "/coding-plan/status-v2",
                "200 OK",
                json!({
                    "codingplan_free": {"plan_name": "CodingPlan Lite"},
                    "current_usage": {"window_hours": 5, "usage_percent": 100},
                    "window_quota_exhausted": true
                }),
            )
            .await;
            reply(
                &listener,
                "/coding-plan/models-v3?plan_type=Lite",
                "503 Service Unavailable",
                json!({"error": "private-error-body"}),
            )
            .await;
        });
        output.unwrap()
    })
    .await
    .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("private-error-body"));
    let status: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(status["codingplan_status"], "available");
    assert!(status["codingplan"]["models"].is_null());
    assert_eq!(
        status["codingplan"]["usage_window"],
        json!({
            "metric": "tokens", "window_hours": 5, "used_percent": 100.0,
            "resets_at": null, "quota_exhausted": true
        })
    );
}
