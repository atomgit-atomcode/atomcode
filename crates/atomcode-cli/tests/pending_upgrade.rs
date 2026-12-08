//! A staged upgrade moves the binary forward or not at all. Run against the real
//! binary, because what must not happen is the file on disk being replaced.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const STAGED: &str = "#!/bin/sh\necho staged binary ran\n";

struct Run {
    replaced: bool,
    pending_left: bool,
    staged_left: bool,
    stdout: String,
}

/// Launch a copy of the binary whose user tree has `version` staged.
fn launch(version: &str) -> Run {
    let built = Path::new(env!("CARGO_BIN_EXE_atomcode"));
    // Beside the built binary, so a hard link stands in for a copy of it. The
    // updater renames files, so the built one is never written through.
    let dir = tempfile::tempdir_in(built.parent().unwrap()).unwrap();
    let exe = dir.path().join("atomcode");
    // A hard link stands in for a copy of it. The updater renames files, so the
    // built one is never written through. Volumes without hard links (exfat,
    // some network shares) get a real copy, which the updater treats the same —
    // it still only ever renames THIS path.
    if std::fs::hard_link(built, &exe).is_err() {
        std::fs::copy(built, &exe).unwrap();
    }
    let home = dir.path().join("home");
    let staged_dir = home.join("staged");
    std::fs::create_dir_all(&staged_dir).unwrap();
    let staged: PathBuf = staged_dir.join("staged-binary");
    std::fs::write(&staged, STAGED).unwrap();
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pending = staged_dir.join("pending.json");
    std::fs::write(
        &pending,
        serde_json::json!({
            "version": version,
            "staged_path": staged,
            "sha256": format!("{:x}", Sha256::digest(STAGED)),
            "size": STAGED.len(),
            "created_at": "2026-11-30T00:00:00Z",
        })
        .to_string(),
    )
    .unwrap();
    let before = std::fs::metadata(&exe).unwrap().len();
    let output = assert_cmd::Command::new(&exe)
        .env("ATOMCODE_HOME", &home)
        .env("HOME", &home)
        .env("ATOMCODE_OFFLINE", "1")
        .arg("--version")
        .timeout(std::time::Duration::from_secs(60))
        .output()
        .unwrap();
    Run {
        replaced: std::fs::metadata(&exe).unwrap().len() != before,
        pending_left: pending.exists(),
        staged_left: staged.exists(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    }
}

#[test]
fn a_staged_upgrade_that_is_not_newer_never_replaces_the_running_binary() {
    if atomcode_updater::is_package_managed() {
        return;
    }
    let current = env!("CARGO_PKG_VERSION");
    for version in ["v0.0.1".to_string(), format!("v{current}")] {
        let run = launch(&version);
        assert!(!run.replaced, "{version} replaced {current}");
        assert!(run.stdout.contains(current), "{}", run.stdout);
        // Gone, so it is neither offered nor retried on every launch.
        assert!(!run.pending_left && !run.staged_left, "{version} kept");
    }
}

/// The control: without it, an updater that applied nothing would pass above.
#[test]
fn a_newer_staged_upgrade_is_still_applied() {
    if atomcode_updater::is_package_managed() {
        return;
    }
    let run = launch("v9999.0.0");
    assert!(run.replaced);
    assert!(run.stdout.contains("staged binary ran"), "{}", run.stdout);
    assert!(!run.pending_left);
}
