//! Integration assertion for the setup machine-local state relocation: in an
//! ordinary project whose root `.gitignore` never got the repo-root
//! `.atomcode/local/` marker (or no root `.gitignore` at all), a setup change
//! writes `.setup.lock` and the wildcard `.gitignore` sentinel under
//! `<project>/<product>/local/`, and NONE of them may reach `git status` — the sentinel protects them even
//! when the setup wizard never ran.

use std::path::Path;
use std::process::Command;

use atomcode_capabilities::setup::lock::{acquire_project_change, LockError, SetupLock};
use atomcode_capabilities::ProductDirs;

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("git must be available for this integration test");
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn setup_machine_local_state_never_reaches_git_status() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // An ordinary project: the root .gitignore ignores build noise but NOT the
    // product dir — the repo-root marker the setup wizard would append is absent.
    std::fs::write(root.join(".gitignore"), "node_modules/\n").unwrap();
    git(root, &["init", "--quiet"]);

    let user = tempfile::tempdir().unwrap();
    let dirs = ProductDirs::new(user.path(), ".test-product");
    drop(acquire_project_change(&dirs.project(root), false).expect("nothing holds it"));

    // The machine-local state exists under `local/`, sentinel included.
    let local = dirs.project(root).join("local");
    let sentinel = std::fs::read_to_string(local.join(".gitignore")).unwrap();
    assert_eq!(sentinel, "*\n", "wildcard sentinel must be in place");
    assert!(local.join(".setup.lock").is_file());

    // Neither path (nor anything else under `local/`) shows up in
    // `git status` — the sentinel's `*` covers the whole directory.
    let porcelain = git(root, &["status", "--porcelain"]);
    let product_name = dirs.project_dir_name();
    for guarded in [
        format!("{product_name}/local/.setup.lock"),
        format!("{product_name}/local/.gitignore"),
    ] {
        assert!(
            !porcelain.lines().any(|l| l.contains(&guarded)),
            "{guarded} leaked into git status:\n{porcelain}"
        );
    }
    assert!(
        !porcelain.lines().any(|l| l.contains(product_name)),
        "the product dir itself leaked into git status:\n{porcelain}"
    );
}

#[test]
fn a_change_refuses_unprotected_local_rules_without_changing_them() {
    let tmp = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    let project = ProductDirs::new(user.path(), ".test-product").project(tmp.path());
    let local = project.join("local");
    std::fs::create_dir_all(&local).unwrap();
    for rules in ["/keep-me\n", "*\n!.setup.lock\n"] {
        let ignore = local.join(".gitignore");
        std::fs::write(&ignore, rules).unwrap();
        let error = acquire_project_change(&project, false).err().unwrap();
        assert!(error.to_string().contains("wildcard"), "{error}");
        assert_eq!(std::fs::read_to_string(ignore).unwrap(), rules);
        assert!(!local.join(".setup.lock").exists());
    }
}

#[test]
fn shared_setup_writes_hold_both_ignored_lock_locations() {
    let tmp = tempfile::tempdir().unwrap();
    git(tmp.path(), &["init", "--quiet"]);
    let project_dir = tmp.path().join(".test-product");
    let local = project_dir.join("local");

    let legacy = SetupLock::acquire(&project_dir, false).unwrap();
    assert!(matches!(
        acquire_project_change(&project_dir, false),
        Err(LockError::Held { .. })
    ));
    drop(legacy);
    let merged_release = SetupLock::acquire(&local, false).unwrap();
    assert!(matches!(
        acquire_project_change(&project_dir, false),
        Err(LockError::Held { .. })
    ));
    drop(merged_release);

    let shared = acquire_project_change(&project_dir, false).unwrap();
    for dir in [&project_dir, &local] {
        assert!(dir.join(".setup.lock").is_file());
        assert!(matches!(
            SetupLock::acquire(dir, false),
            Err(LockError::Held { .. })
        ));
    }
    assert!(git(
        tmp.path(),
        &["status", "--porcelain", "--untracked-files=all"]
    )
    .is_empty());
    drop(shared);
    assert!(acquire_project_change(&project_dir, false).is_ok());
}
