//! Integration assertion for the setup machine-local state relocation: in an
//! ordinary project whose root `.gitignore` never got the repo-root
//! `.atomcode/local/` marker (or no root `.gitignore` at all), acknowledging the
//! capability recommendations writes `capability-notices.json`, `.setup.lock`
//! and the wildcard `.gitignore` sentinel under `<project>/<product>/local/`,
//! and NONE of them may reach `git status` — the sentinel protects them even
//! when the setup wizard never ran.

use std::path::Path;
use std::process::Command;

use atomcode::project_setup::ProjectSetup;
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
    // A stack signal so the capability catalog is non-empty and `dismiss`
    // actually writes notices.
    std::fs::write(root.join("package.json"), "{}").unwrap();
    // An ordinary project: the root .gitignore ignores build noise but NOT the
    // product dir — the repo-root marker the setup wizard would append is absent.
    std::fs::write(root.join(".gitignore"), "node_modules/\n").unwrap();
    git(root, &["init", "--quiet"]);

    let user = tempfile::tempdir().unwrap();
    let dirs = ProductDirs::new(user.path(), ".test-product");
    let setup = ProjectSetup {
        root: root.into(),
        dirs,
        config_path: user.path().join("config.toml"),
    };
    setup.dismiss().expect("dismiss should succeed");

    // The machine-local state exists under `local/`, sentinel included.
    let local = setup.dirs.project(&setup.root).join("local");
    let sentinel = std::fs::read_to_string(local.join(".gitignore")).unwrap();
    assert_eq!(sentinel, "*\n", "wildcard sentinel must be in place");
    assert!(local.join("capability-notices.json").is_file());
    assert!(local.join(".setup.lock").is_file());

    // None of the three paths (nor anything else under `local/`) shows up in
    // `git status` — the sentinel's `*` covers the whole directory.
    let porcelain = git(root, &["status", "--porcelain"]);
    let product_name = setup.dirs.project_dir_name();
    for guarded in [
        format!("{product_name}/local/capability-notices.json"),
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
