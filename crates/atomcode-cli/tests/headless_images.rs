//! Exercise local image validation and the headless CLI-to-provider path.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::Value;
use std::{fs, path::Path, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const RED_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
const BLUE_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC";

async fn receive_model_request(listener: &TcpListener) -> Value {
    let (stream, _) = listener.accept().await.unwrap();
    let mut stream = BufReader::new(stream);
    let mut content_length = None;
    loop {
        let mut line = String::new();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                content_length = Some(value.trim().parse().unwrap());
            }
        }
    }
    let mut request = vec![0; content_length.expect("request body length")];
    stream.read_exact(&mut request).await.unwrap();

    let body = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(reply.as_bytes()).await.unwrap();
    serde_json::from_slice(&request).unwrap()
}

#[tokio::test]
async fn both_headless_prompt_forms_send_images_in_flag_order() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = root.join("project");
    fs::create_dir(&work).unwrap();
    fs::write(root.join("task.md"), "Compare both.").unwrap();
    fs::write(root.join("red.png"), STANDARD.decode(RED_PNG).unwrap()).unwrap();
    fs::write(root.join("blue image"), STANDARD.decode(BLUE_PNG).unwrap()).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = root.join("config.toml");
    fs::write(
        &config,
        format!(
            r#"
default_model = "vision"
[provider_accounts.local]
provider = "openai-compatible"
base_url = "http://{}/v1"
api_key = "fixture"
[models.vision]
account = "local"
model = "vision-fixture"
supports_vision = true
"#,
            listener.local_addr().unwrap()
        ),
    )
    .unwrap();

    for prompt in [["-p", "Compare both."], ["--prompt-file", "task.md"]] {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_atomcode"));
        command
            .kill_on_drop(true)
            .current_dir(root)
            .env("ATOMCODE_HOME", root.join("state"))
            .env("NO_PROXY", "127.0.0.1")
            .env_remove("ATOMCODE_SEED_CONFIG")
            .env_remove("ATOMCODE_OFFLINE")
            .args(["--dev", "--no-telemetry", "--ephemeral", "--no-tools"])
            .arg("--config")
            .arg(&config)
            .arg("-C")
            .arg(&work)
            .args(prompt)
            .args(["--image", "blue image", "--image", "red.png"]);

        let (output, request) = tokio::time::timeout(Duration::from_secs(30), async {
            let output = command.output();
            tokio::pin!(output);
            let request = tokio::select! {
                output = &mut output => {
                    panic!("CLI exited before sending the request: {:?}", output.unwrap());
                }
                request = receive_model_request(&listener) => request,
            };
            (output.await.unwrap(), request)
        })
        .await
        .unwrap();
        assert!(output.status.success(), "{output:?}");
        let messages = request["messages"]
            .as_array()
            .expect("chat completion request should have messages");
        let parts = messages
            .iter()
            .filter(|message| message["role"] == "user")
            .filter_map(|message| message["content"].as_array())
            .find(|parts| parts.iter().any(|part| part["text"] == "Compare both."))
            .unwrap_or_else(|| {
                panic!(
                    "missing multimodal prompt for model {}: {:?}",
                    request["model"],
                    messages
                        .iter()
                        .filter(|message| message["role"] == "user")
                        .collect::<Vec<_>>()
                )
            });
        let urls: Vec<_> = parts
            .iter()
            .filter_map(|part| part["image_url"]["url"].as_str())
            .collect();
        assert_eq!(
            urls,
            [
                format!("data:image/png;base64,{BLUE_PNG}"),
                format!("data:image/png;base64,{RED_PNG}"),
            ],
        );
    }
}

fn cli(dir: &Path) -> assert_cmd::Command {
    let mut command = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"));
    command
        .current_dir(dir)
        .env("ATOMCODE_HOME", dir.join("state"))
        .args(["--dev", "--no-telemetry"])
        .timeout(Duration::from_secs(30));
    command
}

#[test]
fn invalid_image_paths_fail_before_headless_config_startup() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut broken = STANDARD.decode(RED_PNG).unwrap();
    broken.truncate(46);
    fs::write(root.join("broken.png"), broken).unwrap();
    fs::File::create(root.join("oversized.png"))
        .unwrap()
        .set_len(20 * 1024 * 1024 + 1)
        .unwrap();

    for (path, error) in [
        ("missing.png", "cannot read image missing.png"),
        ("broken.png", "invalid image broken.png"),
        ("oversized.png", "image oversized.png exceeds 20 MiB"),
    ] {
        cli(root)
            .args(["--config", "missing.toml", "-p", "Inspect", "--image", path])
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicates::str::contains(error));
    }
}

#[test]
fn image_requires_a_headless_prompt() {
    let dir = tempfile::tempdir().unwrap();
    cli(dir.path())
        .args(["--image", "file.png"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("--prompt-file"));
}

#[test]
fn early_subcommands_reject_headless_images() {
    let dir = tempfile::tempdir().unwrap();
    cli(dir.path())
        .args(["-p", "Inspect", "--image", "file.png", "sessions", "list"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains(
            "--image applies to the main headless coding agent",
        ));
}
