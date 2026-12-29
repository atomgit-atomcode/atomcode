//! `atomcode -p … --read-only`, against a model that tries to do more than read.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Answer one chat request with `delta`, and return the request.
fn answer(stream: TcpStream, reply: impl FnOnce(&Value) -> Value) -> Value {
    let mut stream = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    let request: Value = serde_json::from_slice(&body).unwrap();
    let delta = reply(&request);
    let finish = if delta.get("tool_calls").is_some() {
        "tool_calls"
    } else {
        "stop"
    };
    let chunk = json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
    write!(
        stream.get_mut(),
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    request
}

/// A project beside a config, and a model that makes `calls` and then says "done".
struct Run {
    dir: tempfile::TempDir,
    output: std::process::Output,
    requests: Vec<Value>,
}

impl Run {
    /// `calls` gets the directory that holds `project/` and a file beside it.
    fn new(flags: &[&str], calls: impl FnOnce(&Path) -> Vec<(&'static str, Value)>) -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let work = dir.path().join("project");
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("notes.txt"), "the-content").unwrap();
        std::fs::write(work.join(".env"), "KEY=a-secret").unwrap();
        let beside = "fn asked() { not_yours(); }\nfn not_yours() {}\n";
        std::fs::write(dir.path().join("beside.rs"), beside).unwrap();
        std::fs::write(dir.path().join("not_yours.txt"), "").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            format!(
                r#"
default_model = "stub"
[permissions]
default_mode = "auto"
[provider_accounts.local]
provider = "openai-compatible"
base_url = "http://{}/v1"
api_key = "fixture"
[models.stub]
account = "local"
model = "stub"
"#,
                listener.local_addr().unwrap()
            ),
        )
        .unwrap();

        let tool_calls: Vec<Value> = calls(dir.path())
            .iter()
            .enumerate()
            .map(|(index, (name, arguments))| {
                json!({"index": index, "id": name, "type": "function",
                       "function": {"name": name, "arguments": arguments.to_string()}})
            })
            .collect();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let request = answer(stream.unwrap(), |request| {
                    let answered = request["messages"]
                        .as_array()
                        .is_some_and(|all| all.iter().any(|message| message["role"] == "tool"));
                    if answered {
                        json!({"content": "done"})
                    } else {
                        json!({"tool_calls": tool_calls})
                    }
                });
                seen.lock().unwrap().push(request);
            }
        });

        let output = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"))
            .current_dir(&work)
            .env("ATOMCODE_HOME", dir.path().join("state"))
            .env("NO_PROXY", "127.0.0.1")
            .env_remove("ATOMCODE_SEED_CONFIG")
            .env_remove("ATOMCODE_OFFLINE")
            .args(["--dev", "--no-telemetry", "--ephemeral"])
            .args(flags)
            .arg("--config")
            .arg(dir.path().join("config.toml"))
            .args(["-p", "Tidy up"])
            .timeout(std::time::Duration::from_secs(60))
            .output()
            .unwrap();
        let requests = std::mem::take(&mut *requests.lock().unwrap());
        assert!(requests.len() >= 2, "{output:?}");
        Self {
            dir,
            output,
            requests,
        }
    }

    fn offered(&self) -> Vec<&str> {
        self.requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .collect()
    }

    /// What the model was told its call to `name` came to.
    fn result(&self, name: &str) -> String {
        self.requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["tool_call_id"] == name)
            .unwrap_or_else(|| panic!("no result for {name}"))["content"]
            .to_string()
    }
}

fn write_and_run(dir: &Path) -> Vec<(&'static str, Value)> {
    let work = dir.join("project");
    vec![
        (
            "write_file",
            json!({"file_path": work.join("written.txt"), "content": "x"}),
        ),
        ("bash", json!({"command": "echo x > ran.txt"})),
        ("read_file", json!({"file_path": work.join("notes.txt")})),
    ]
}

#[test]
fn a_model_that_tries_to_write_or_run_only_gets_to_read() {
    let run = Run::new(&["--read-only"], write_and_run);
    assert!(run.output.status.success(), "{:?}", run.output);
    assert_eq!(String::from_utf8_lossy(&run.output.stdout).trim(), "done");
    let offered = run.offered();
    assert!(offered.contains(&"read_file"), "{offered:?}");
    let listed = atomcode_coding::read_only::READ_ONLY_TOOLS;
    assert!(
        offered.iter().all(|name| listed.contains(name)),
        "{offered:?}"
    );
    assert!(run.result("read_file").contains("the-content"));
    let work = run.dir.path().join("project");
    assert!(!work.join("written.txt").exists());
    assert!(!work.join("ran.txt").exists());

    // The same calls do take effect without the flag.
    let run = Run::new(&[], write_and_run);
    let work = run.dir.path().join("project");
    assert!(work.join("written.txt").exists(), "{:?}", run.output);
    assert!(work.join("ran.txt").exists(), "{:?}", run.output);
}

/// The config above says `default_mode = "auto"`, which approves this read.
#[test]
fn a_configured_auto_mode_does_not_open_credentials() {
    let secret = |dir: &Path| {
        let file = dir.join("project/.env");
        vec![("read_file", json!({"file_path": file}))]
    };
    let run = Run::new(&["--read-only"], secret);
    assert!(!run.result("read_file").contains("a-secret"));
    assert_eq!(run.output.status.code(), Some(2), "{:?}", run.output);

    let run = Run::new(&[], secret);
    assert!(run.result("read_file").contains("a-secret"));
}

/// Every tool that takes a path, pointed beside the project.
#[test]
fn nothing_reaches_outside_the_project() {
    let run = Run::new(&["--read-only"], |dir| {
        let file = dir.join("beside.rs");
        vec![
            ("read_file", json!({"file_path": file})),
            ("grep", json!({"pattern": "asked", "path": dir})),
            ("glob", json!({"pattern": "*.txt", "path": dir})),
            ("list_directory", json!({"path": dir})),
            ("blast_radius", json!({"file": file})),
            ("file_dependencies", json!({"file": file})),
            ("trace_callees", json!({"symbol": "asked", "file": file})),
            ("list_symbols", json!({"file_path": file})),
            ("read_symbol", json!({"file_path": file, "symbol": "asked"})),
            ("find_references", json!({"symbol": "asked", "path": dir})),
        ]
    });
    let results: Vec<_> = run.requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect();
    assert_eq!(results.len(), 10);
    for result in results {
        assert!(!result.to_string().contains("not_yours"), "{result}");
    }
}
