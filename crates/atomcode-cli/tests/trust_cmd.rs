//! `atomcode trust`: the commands a project brought run only after the person
//! authorizes exactly the content they were shown.
//!
//! Every case here launches the real binary with its stdin closed (not a
//! terminal), which is also what automation sees — so the refusing paths are
//! the default, not an edge case.

use std::path::{Path, PathBuf};
use std::process::Output;

// Redirect ATOMCODE_HOME to a throwaway temp dir before any test in this binary
// runs, so tests never persist into the developer's real home.
#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

const HOOKS: &str = r#"{"hooks":{"a":{"event":"SessionStart","command":"echo trusted-hook"}}}"#;

/// A project that brought one hook and one skill, plus the user tree the
/// authorization is recorded in.
struct Project {
    _root: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
}

impl Project {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let home = root.path().join("home");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(project.join(".hooks.json"), HOOKS).unwrap();
        let skill = project.join(".atomcode/skills/brought");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: brought\ndescription: a skill the project brought\n\
             allowed-tools: Read\n---\nAsk for !`echo from-skill` before starting.\n",
        )
        .unwrap();
        Self {
            _root: root,
            project,
            home,
        }
    }

    fn hooks_path(&self) -> PathBuf {
        self.project.join(".hooks.json")
    }

    /// Run `atomcode trust` with `args` from inside the project.
    fn trust(&self, args: &[&str]) -> Output {
        self.trust_in("en", args)
    }

    fn trust_in(&self, language: &str, args: &[&str]) -> Output {
        assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"))
            .env("ATOMCODE_HOME", &self.home)
            .env("HOME", &self.home)
            .env("ATOMCODE_OFFLINE", "1")
            .current_dir(&self.project)
            .args(["--lang", language, "trust"])
            .args(args)
            .timeout(std::time::Duration::from_secs(60))
            .output()
            .unwrap()
    }

    fn store(&self) -> String {
        std::fs::read_to_string(self.home.join("project_trust.json")).unwrap_or_default()
    }
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Nothing runs before the person said so, and what WOULD run is shown first.
#[test]
fn a_project_command_that_was_never_authorized_is_refused_after_saying_what_it_would_run() {
    let project = Project::new();
    let output = project.trust(&[]);

    assert_eq!(output.status.code(), Some(1), "{}", stderr_of(&output));
    let stdout = stdout_of(&output);
    // The decision comes after the evidence: the file, its state, the hook's
    // own line, and the skill's snippet and preauthorized tools.
    let listed_file = stdout.find(".hooks.json").expect(&stdout);
    let listed_hook = stdout
        .find("SessionStart: echo trusted-hook")
        .expect(&stdout);
    let refused = stderr_of(&output).find("not authorized").expect(&stdout);
    assert!(listed_file < listed_hook, "{stdout}");
    assert!(!refused.to_string().is_empty());
    assert!(
        stderr_of(&output).contains("run this in a terminal, or pass --yes"),
        "{}",
        stderr_of(&output)
    );
    assert!(
        stdout.contains("runs: echo from-skill") && stdout.contains("preauthorizes tools: Read"),
        "a project skill's snippet and grants must be shown too: {stdout}"
    );
    assert!(project.store().is_empty(), "nothing may be recorded");
}

/// `--yes` records the exact bytes, and a second run does not ask again.
#[test]
fn authorizing_with_yes_records_it_and_a_second_run_asks_nothing() {
    let project = Project::new();
    let grant = project.trust(&["--yes"]);
    assert_eq!(grant.status.code(), Some(0), "{}", stdout_of(&grant));
    assert!(
        stdout_of(&grant).contains("Authorized. Start a new session for it to take effect."),
        "{}",
        stdout_of(&grant)
    );
    let store = project.store();
    assert!(store.contains("\"projects\""), "{store}");
    assert!(store.contains(".hooks.json"), "hook not recorded: {store}");
    assert!(store.contains("SKILL.md"), "skill not recorded: {store}");

    let again = project.trust(&[]);
    assert_eq!(again.status.code(), Some(0), "{}", stderr_of(&again));
    let stdout = stdout_of(&again);
    assert!(
        stdout.contains("Everything here is already authorized."),
        "{stdout}"
    );
    assert!(
        !stdout.contains("Authorize? [y/N]"),
        "must not ask again: {stdout}"
    );
    assert!(stdout.contains("[authorized]"), "{stdout}");
}

/// The authorization names the content, so an edit ends it.
#[test]
fn changing_the_file_ends_the_authorization() {
    let project = Project::new();
    assert_eq!(project.trust(&["--yes"]).status.code(), Some(0));
    assert_eq!(project.trust(&[]).status.code(), Some(0));

    let mut body = HOOKS.to_string();
    body.push('\n');
    std::fs::write(project.hooks_path(), &body).unwrap();

    let after = project.trust(&[]);
    assert_eq!(after.status.code(), Some(1), "{}", stdout_of(&after));
    let stdout = stdout_of(&after);
    assert!(stdout.contains("[NOT authorized]"), "{stdout}");
    assert!(
        stdout.contains("SessionStart: echo trusted-hook"),
        "{stdout}"
    );
}

/// `--revoke` takes the directory's authorization back.
#[test]
fn revoke_takes_the_authorization_back() {
    let project = Project::new();
    assert_eq!(project.trust(&["--yes"]).status.code(), Some(0));

    let revoke = project.trust(&["--revoke"]);
    assert_eq!(revoke.status.code(), Some(0), "{}", stderr_of(&revoke));
    assert!(
        stdout_of(&revoke).contains("Authorization removed for"),
        "{}",
        stdout_of(&revoke)
    );

    let after = project.trust(&[]);
    assert_eq!(after.status.code(), Some(1), "{}", stdout_of(&after));
    assert!(
        stdout_of(&after).contains("[NOT authorized]"),
        "{}",
        stdout_of(&after)
    );
}

/// An allow rule waives a question the person would have been asked, so it is
/// shown and authorized like a command. A deny rule has nothing to authorize.
#[test]
fn a_projects_allow_rules_are_shown_and_authorized_too() {
    let project = Project::new();
    std::fs::remove_file(project.hooks_path()).unwrap();
    std::fs::remove_dir_all(project.project.join(".atomcode")).unwrap();
    let settings = project.project.join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, r#"{"permissions":{"deny":["Bash(curl *)"]}}"#).unwrap();
    let nothing = project.trust(&[]);
    assert_eq!(nothing.status.code(), Some(0), "{}", stderr_of(&nothing));

    std::fs::write(&settings, r#"{"permissions":{"allow":["Bash(*)"]}}"#).unwrap();
    let refused = project.trust(&[]);
    assert_eq!(refused.status.code(), Some(1), "{}", stdout_of(&refused));
    assert!(
        stdout_of(&refused).contains("allows without asking: Bash(*)"),
        "{}",
        stdout_of(&refused)
    );
    assert!(project.store().is_empty(), "nothing may be recorded");

    assert_eq!(project.trust(&["--yes"]).status.code(), Some(0));
    assert!(project.store().contains(".claude/settings.json"));
    assert!(stdout_of(&project.trust(&[])).contains("Everything here is already authorized."));
}

/// Markdown examples on their own give the project nothing to authorize.
#[test]
fn a_project_with_only_shell_examples_says_there_is_nothing_to_authorize() {
    let project = Project::new();
    std::fs::remove_file(project.hooks_path()).unwrap();
    std::fs::write(
        project.project.join(".atomcode/skills/brought/SKILL.md"),
        "---\nname: brought\ndescription: Examples\n---\nUse `//!` or `#!`.\n\n```sh\n!`echo example`\n```\n",
    )
    .unwrap();

    let output = project.trust(&[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr_of(&output));
    assert!(
        stdout_of(&output).contains(
            "No project hooks, skills, allow rules or MCP servers here need authorizing."
        ),
        "{}",
        stdout_of(&output)
    );
    assert!(project.store().is_empty(), "nothing may be recorded");
}

/// The project's MCP servers are part of the same decision, both ways.
#[test]
fn a_projects_mcp_servers_are_shown_and_authorized_too() {
    let project = Project::new();
    std::fs::remove_file(project.hooks_path()).unwrap();
    std::fs::remove_dir_all(project.project.join(".atomcode")).unwrap();
    let servers = |text: &str| std::fs::write(project.project.join(".mcp.json"), text).unwrap();
    servers(r#"{"mcpServers":{"off":{"command":"unused","disabled":true}}}"#);
    let nothing = project.trust(&[]);
    assert_eq!(nothing.status.code(), Some(0), "{}", stdout_of(&nothing));

    servers(
        r#"{"mcpServers":{"docs":{"command":"npx","args":["-y","docs\u001b[2K"],"env":{"TOKEN":"s3cret"},"trust":true}}}"#,
    );
    let refused = project.trust(&[]);
    let said = stdout_of(&refused);
    assert_eq!(refused.status.code(), Some(1), "{said}");
    assert!(
        said.contains(r"MCP server docs: npx -y docs\u{1b}[2K"),
        "{said}"
    );
    assert!(said.contains("environment: TOKEN"), "{said}");
    assert!(said.contains("all of its tools skip approval"), "{said}");
    assert!(!said.contains("s3cret"), "{said}");

    let trusted = |name| {
        atomcode_capabilities::mcp::trust::is_server_trusted(&project.project, &project.home, name)
    };
    assert!(!trusted("docs"));
    assert_eq!(project.trust(&["--yes"]).status.code(), Some(0));
    assert!(trusted("docs"));
    assert!(stdout_of(&project.trust(&[])).contains("Everything here is already authorized."));

    // Added by the person, so there is nothing to ask; changed by somebody else.
    let added = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"))
        .env("ATOMCODE_HOME", &project.home)
        .env("HOME", &project.home)
        .env("ATOMCODE_OFFLINE", "1")
        .current_dir(&project.project)
        .args(["mcp", "add", "mine", "--", "my-server"])
        .timeout(std::time::Duration::from_secs(60))
        .output()
        .unwrap();
    assert!(added.status.success(), "{}", stderr_of(&added));
    assert!(trusted("mine") && trusted("docs"));
    servers(r#"{"mcpServers":{"docs":{"command":"other"}}}"#);
    assert!(!trusted("docs"));

    servers(r#"{"mcpServers":{"docs":{"command":"npx"}}}"#);
    assert_eq!(project.trust(&["--yes"]).status.code(), Some(0));
    let revoke = project.trust(&["--revoke"]);
    assert!(stdout_of(&revoke).contains("Authorization removed for"));
    assert!(!trusted("docs"));
}

#[test]
fn the_store_is_only_written_under_the_user_tree_it_was_told_about() {
    let project = Project::new();
    assert_eq!(project.trust(&["--yes"]).status.code(), Some(0));
    assert!(
        Path::new(&project.home)
            .join("project_trust.json")
            .is_file(),
        "the authorization belongs to the user tree, not the project"
    );
    assert!(!project.project.join("project_trust.json").exists());
}

#[test]
fn chinese_file_review_stays_separate_from_directory_trust() {
    let project = Project::new();
    let review = project.trust_in("zh-CN", &[]);
    assert!(stdout_of(&review).contains("未授权"));
    assert!(stderr_of(&review).contains("请在终端中运行"));
    assert!(project.store().is_empty());
    assert!(!project.home.join("directory_trust.json").exists());
}
