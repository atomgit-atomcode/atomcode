use std::path::Path;

use atomcode_capabilities::session::{ForkInfo, SessionManager, SessionMeta, StorageOwner};
use atomcode_kernel::{message::Message, session::SessionHeader};
use serde_json::{json, Value};

fn list(home: &Path, cwd: &Path, args: &[&str]) -> Value {
    let output = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"))
        .env("ATOMCODE_HOME", home)
        .current_dir(cwd)
        .args(["sessions", "list", "--json"])
        .args(args)
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    serde_json::from_slice(&output.stdout).unwrap()
}

fn save_session(
    manager: &SessionManager,
    id: &str,
    directory: &Path,
    updated_at: i64,
    fork_root: Option<&str>,
    has_prompt: bool,
) {
    let mut meta = SessionMeta::new(id, directory.to_string_lossy(), updated_at);
    meta.owner = StorageOwner::Native;
    meta.fork_info = fork_root.map(|root| ForkInfo {
        root_id: root.to_owned(),
        parent_id: root.to_owned(),
        forked_at_ms: updated_at,
        base_message_count: 1,
        base_turn_count: 0,
    });
    let lease = manager.acquire_lease(id).unwrap();
    manager
        .create_event_session(&lease, &SessionHeader::new(id), &meta)
        .unwrap();
    if has_prompt {
        manager
            .append_conversation_change(&lease, &[Message::user("hello")], updated_at as u64)
            .unwrap();
        if id != "interrupted" {
            manager
                .update_meta(id, |meta| meta.message_count = 1)
                .unwrap();
        }
    }
}

#[test]
fn empty_catalog_does_not_bootstrap_the_product_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("product");
    assert_eq!(
        list(&home, temp.path(), &[]),
        json!({"schema_version": 1, "sessions": []})
    );
    assert!(!home.exists());
}

#[test]
fn json_uses_native_ids_and_filters_before_limiting() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("product");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    // Both working directories live in one storage bucket. The directory
    // filter must use the recorded workspace, independent of bucket layout.
    let manager =
        SessionManager::with_root(SessionManager::sessions_root(&home).join("0000000000000001"));
    save_session(&manager, "original", &workspace, 100, None, true);
    save_session(&manager, "fork", &workspace, 200, Some("original"), true);
    save_session(&manager, "interrupted", &workspace, 300, None, true);
    save_session(&manager, "elsewhere", temp.path(), 400, None, true);
    save_session(&manager, "empty", &workspace, 500, None, false);

    let all = list(&home, temp.path(), &[]);
    let ids: Vec<_> = all["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["elsewhere", "interrupted", "fork", "original"]);
    let filtered = list(&home, temp.path(), &["--cwd", "workspace", "--limit", "2"]);
    assert_eq!(
        filtered,
        json!({
            "schema_version": 1,
            "sessions": [
                {
                    "id": "interrupted", "name": "session-interrupted",
                    "working_dir": workspace, "message_count": 0, "updated_at": 300,
                    "fork_root_id": null, "needs_newer_version": false,
                    "working_directory_available": true
                },
                {
                    "id": "fork", "name": "session-fork",
                    "working_dir": workspace, "message_count": 1, "updated_at": 200,
                    "fork_root_id": "original", "needs_newer_version": false,
                    "working_directory_available": true
                }
            ]
        })
    );
}
