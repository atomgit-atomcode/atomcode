use std::path::Path;

use atomcode_capabilities::session::{ForkInfo, SessionManager, SessionMeta, StorageOwner};
use atomcode_capabilities::ProductDirs;
use atomcode_kernel::{
    message::{Message, SessionSnapshot},
    session::SessionHeader,
};
use serde_json::{json, Value};

/// The dirs the binary resolves from `ATOMCODE_HOME`: only the user tree matters
/// to the sessions root, so the project dir name is irrelevant here.
fn dirs(home: &Path) -> ProductDirs {
    ProductDirs::new(home, ".sessions-cli-test")
}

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
    let manager = SessionManager::with_root(
        SessionManager::sessions_root(&dirs(&home)).join("0000000000000001"),
    );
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
                    "fork_root_id": null, "legacy": false, "needs_newer_version": false,
                    "working_directory_available": true
                },
                {
                    "id": "fork", "name": "session-fork",
                    "working_dir": workspace, "message_count": 1, "updated_at": 200,
                    "fork_root_id": "original", "legacy": false, "needs_newer_version": false,
                    "working_directory_available": true
                }
            ]
        })
    );
}

#[test]
fn json_lists_legacy_history_without_importing_it() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("product");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let bucket = SessionManager::sessions_root(&dirs(&home)).join("0000000000000001");
    std::fs::create_dir_all(&bucket).unwrap();
    let source = bucket.join("old.json");
    let contents = serde_json::to_vec(&json!({
        "id": "old",
        "name": "Previous conversation",
        "working_dir": workspace,
        "created_at": 10,
        "updated_at": 20,
        "messages": [{"role": "user", "content": {"Text": "hello"}}]
    }))
    .unwrap();
    std::fs::write(&source, &contents).unwrap();
    assert_eq!(
        list(&home, temp.path(), &["--cwd", "workspace", "--limit", "1"]),
        json!({
            "schema_version": 1,
            "sessions": [{
                "id": "old", "name": "Previous conversation",
                "working_dir": workspace, "message_count": 1, "updated_at": 20_000,
                "fork_root_id": null, "legacy": true, "needs_newer_version": false,
                "working_directory_available": true
            }]
        })
    );
    assert_eq!(std::fs::read(&source).unwrap(), contents);
    assert_eq!(std::fs::read_dir(&bucket).unwrap().count(), 1);

    let manager = SessionManager::with_root(bucket);
    let lease = manager.acquire_lease("old").unwrap();
    atomcode_daemon::legacy_convert::converge_session(&manager, &lease).unwrap();
    drop(lease);
    assert_eq!(
        list(&home, temp.path(), &[])["sessions"][0]["legacy"],
        false
    );
}

#[test]
fn json_lists_pre_event_sessions_with_metadata_and_a_transcript() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("product");
    let bucket = SessionManager::sessions_root(&dirs(&home)).join("0000000000000001");
    let manager = SessionManager::with_root(bucket);
    let mut meta = SessionMeta::new("previous", temp.path().to_string_lossy(), 1_000);
    meta.owner = StorageOwner::Native;
    meta.message_count = 1;
    manager.write_meta(&meta).unwrap();
    manager
        .save_snapshot(
            "previous",
            &SessionSnapshot::new(vec![Message::user("hello")]),
        )
        .unwrap();
    std::fs::write(
        manager.jsonl_path("previous").unwrap(),
        b"{\"v\":1,\"session_id\":\"previous\",\"turn_id\":1,\"user\":\"hello\"}\n",
    )
    .unwrap();

    let result = list(&home, temp.path(), &[]);
    assert_eq!(result["sessions"][0]["id"], "previous");
    assert_eq!(result["sessions"][0]["legacy"], false);
    assert!(!manager.events_path("previous").unwrap().exists());
}

#[test]
fn session_usage_sums_recorded_calls_without_counting_cached_tokens_twice() {
    use atomcode_kernel::{
        session::{LoggedEvent, SessionEvent},
        stream::TokenUsage,
    };
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("product");
    let root = SessionManager::sessions_root(&dirs(&home));
    let manager = SessionManager::with_root(root.join("0000000000000001"));
    save_session(&manager, "metered", temp.path(), 1, None, false);
    let lease = manager.acquire_lease("metered").unwrap();
    let events = [1, 2].map(|seq| LoggedEvent {
        seq,
        at: seq,
        event: SessionEvent::Usage {
            turn: 1,
            round: seq as u32,
            usage: TokenUsage {
                prompt: 100,
                completion: 10,
                cached: 50,
            },
        },
    });
    manager.append_events(&lease, &events).unwrap();
    let run = |id: &str| command_for_usage(&home, id);
    let output = run("metered").success().stderr("");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.get_output().stdout).unwrap(),
        json!({
            "schema_version":1, "session_id":"metered", "usage_records":2,
            "prompt_tokens":200, "completion_tokens":20, "cached_tokens":100, "total_tokens":220
        })
    );
    run("unknown").code(1).stdout("");
    let other = SessionManager::with_root(root.join("0000000000000002"));
    save_session(&other, "metered", temp.path(), 2, None, true);
    run("metered").code(1).stdout("");
}

#[test]
fn fork_usage_excludes_parent_calls_and_rejects_a_missing_header() {
    use atomcode_kernel::{
        session::{LoggedEvent, SessionEvent},
        stream::TokenUsage,
    };
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("product");
    let manager = SessionManager::with_root(
        SessionManager::sessions_root(&dirs(&home)).join("0000000000000001"),
    );
    let mut header = SessionHeader::new("fork");
    header.parent = Some("source".into());
    header.inherited = 1;
    let mut meta = SessionMeta::new("fork", temp.path().to_string_lossy(), 1);
    meta.owner = StorageOwner::Native;
    meta.message_count = 1;
    let lease = manager.acquire_lease("fork").unwrap();
    manager
        .create_event_session(&lease, &header, &meta)
        .unwrap();
    let events = [1, 2].map(|seq| LoggedEvent {
        seq,
        at: seq,
        event: SessionEvent::Usage {
            turn: seq,
            round: 1,
            usage: TokenUsage {
                prompt: seq as u32 * 10,
                completion: 1,
                cached: 0,
            },
        },
    });
    manager.append_events(&lease, &events).unwrap();
    let run = || command_for_usage(&home, "fork");
    let output = run().success().stderr("");
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["usage_records"], 1);
    assert_eq!(report["total_tokens"], 21);
    std::fs::write(manager.events_path("fork").unwrap(), "").unwrap();
    run().code(1).stdout("");
}

fn command_for_usage(home: &Path, id: &str) -> assert_cmd::assert::Assert {
    assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"))
        .env("ATOMCODE_HOME", home)
        .args(["usage", "--session", id, "--json"])
        .assert()
}
