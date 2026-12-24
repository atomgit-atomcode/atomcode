//! Exercise the installed command shape against isolated project and user files.
use atomcode_capabilities::mcp::{parse_mcp_servers, McpConfigSource, McpTransportConfig};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

const URL: &str = "https://oa.atomgit.com/api/mcp";

fn invoke(root: &Path, args: &[&str], success: bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_atomcode"))
        .current_dir(root)
        .env("ATOMCODE_HOME", root.join("user"))
        .env("ATOMOA_TOKEN", "fixture-secret")
        .args(["--no-telemetry", "mcp", "add"])
        .args(args)
        .output()
        .unwrap();
    for stream in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains("fixture-secret"));
    }
    assert_eq!(out.status.success(), success, "{out:?}");
}

#[test]
fn http_add_replaces_only_the_named_server_and_preserves_header_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".mcp.json");
    fs::write(&path, r#"{"servers":{"legacy":{"command":"a"}},"mcpServers":{"atomoa":{"command":"old","trust":true},"keep":{"command":"b"}},"other":7}"#).unwrap();
    invoke(
        dir.path(),
        &[
            "--transport",
            "http",
            "atomoa",
            URL,
            "--header",
            "Authorization: Bearer fixture-secret",
            "-H",
            "X-Trace: a:b",
        ],
        true,
    );
    let text = fs::read_to_string(&path).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["other"], 7);
    assert!(v.get("servers").is_none());
    assert_eq!(v["mcpServers"]["legacy"]["command"], "a");
    assert_eq!(v["mcpServers"]["keep"]["command"], "b");
    assert_eq!(
        v["mcpServers"]["atomoa"],
        json!({"url":URL,"headers":{"Authorization":"Bearer fixture-secret","X-Trace":"a:b"}})
    );
    let servers = parse_mcp_servers(&text, McpConfigSource::Project).unwrap();
    assert!(servers.iter().any(|s| matches!(&s.config, McpTransportConfig::Http{url,headers,auth:None,..} if url == URL && headers["Authorization"] == "Bearer fixture-secret")));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn user_scope_preserves_references_and_stdio_still_accepts_forwarded_flags() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    invoke(
        root,
        &[
            "-t",
            "http",
            "--scope",
            "user",
            "-H",
            "Authorization: Bearer ${ATOMOA_TOKEN}",
            "atomoa",
            URL,
        ],
        true,
    );
    invoke(root, &["legacy", "node", "server.js", "--global"], true);
    assert!(!root.join(".mcp.json").exists());
    let v: Value =
        serde_json::from_str(&fs::read_to_string(root.join("user/mcp.json")).unwrap()).unwrap();
    assert_eq!(
        v["mcpServers"]["atomoa"]["headers"]["Authorization"],
        "Bearer ${ATOMOA_TOKEN}"
    );
    assert_eq!(
        v["mcpServers"]["legacy"],
        json!({"command":"node","args":["server.js"]})
    );
    invoke(
        root,
        &[
            "--transport",
            "stdio",
            "-s",
            "project",
            "-C",
            "sub",
            "local",
            "--",
            "npx",
            "-y",
            "pkg",
            "--header",
            "test",
        ],
        true,
    );
    let v: Value =
        serde_json::from_str(&fs::read_to_string(root.join("sub/.mcp.json")).unwrap()).unwrap();
    assert_eq!(
        v["mcpServers"]["local"],
        json!({"command":"npx","args":["-y","pkg","--header","test"]})
    );
}

#[test]
fn invalid_inputs_leave_files_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".mcp.json");
    fs::write(&path, "{}").unwrap();
    for args in [
        &["-t", "http", "x", URL, "--header", "fixture-secret"][..],
        &["-t", "http", "x", URL, "-H", "X: a\r\nB: fixture-secret"],
        &[
            "-t",
            "http",
            "x",
            URL,
            "-H",
            "X: a",
            "-H",
            "x: fixture-secret",
        ],
        &["-t", "http", "x", URL, "extra"],
        &["-t", "http", "x", "file:///fixture-secret"],
        &[
            "-t",
            "http",
            "x",
            "https:///api/mcp",
            "-H",
            "Authorization: Bearer fixture-secret",
        ],
        &["-t", "http", "x", "http:host/?next=https://other"],
        &["-t", "http", "x", r"https://\host/path"],
        &["-t", "http", "x", "https://user:fixture-secret@host/path"],
        &["x", "cmd", "--header", "Authorization: fixture-secret"],
        &["--scope", "project", "--global", "x", "cmd"],
    ] {
        invoke(dir.path(), args, false);
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
    }
    for raw in ["{invalid", "{/* keep */}", r#"{"servers":[]}"#] {
        fs::write(&path, raw).unwrap();
        invoke(dir.path(), &["-t", "http", "x", URL], false);
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }
}
