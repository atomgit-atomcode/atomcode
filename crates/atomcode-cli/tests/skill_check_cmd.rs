//! `atomcode skill check`: the same loader the runtime uses, callable before
//! startup, with a file and a line for every finding.

use std::path::PathBuf;
use std::process::Output;

#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

struct Project {
    _root: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl Project {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let home = root.path().join("home");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        Self {
            _root: root,
            home,
            project,
        }
    }

    fn write(&self, relative: &str, content: &str) {
        let path = self.project.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with_config(None, args)
    }

    fn run_with_config(&self, config: Option<&str>, args: &[&str]) -> Output {
        let mut command = assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"));
        if let Some(config) = config {
            command.args(["--config", config]);
        }
        command
            .env("ATOMCODE_HOME", &self.home)
            .env("HOME", &self.home)
            // Windows resolves the person's home from `USERPROFILE` (the profile
            // folder API ignores `HOME`), and `~/.agents/skills` / `~/.claude`
            // there must not leak into the counts.
            .env("USERPROFILE", &self.home)
            .env("ATOMCODE_OFFLINE", "1")
            .current_dir(&self.project)
            .arg("skill")
            .args(args)
            .timeout(std::time::Duration::from_secs(60))
            .output()
            .unwrap()
    }
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn valid_skill(project: &Project, name: &str) {
    project.write(
        &format!(".atomcode/skills/{name}/SKILL.md"),
        "---\nname: good\ndescription: A valid skill\nallowed-tools: Read, Bash(git *)\n---\n\
         Read [the guide](references/guide.md).\n",
    );
    project.write(
        &format!(".atomcode/skills/{name}/references/guide.md"),
        "guide\n",
    );
}

#[test]
fn a_valid_project_skill_exits_zero() {
    let project = Project::new();
    valid_skill(&project, "good");
    let output = project.run(&["check"]);
    let stdout = stdout_of(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        stderr_of(&output)
    );
    assert!(stdout.contains("0 error(s)"), "{stdout}");
    assert!(stdout.contains("1 loaded"), "{stdout}");
}

#[test]
fn configured_check_reports_project_trust_without_failing_strict_mode() {
    use atomcode_capabilities::project_trust::{digest, grant};

    let project = Project::new();
    let relative = ".atomcode/skills/project-tool/SKILL.md";
    let contents = "---\nname: project-tool\nallowed-tools: Read\n---\nbody\n";
    project.write(relative, contents);
    let path = project.project.join(relative);
    let home_skill = project.home.join("skills/user-tool/SKILL.md");
    std::fs::create_dir_all(home_skill.parent().unwrap()).unwrap();
    std::fs::write(
        home_skill,
        "---\nname: user-tool\nallowed-tools: Read\n---\nbody\n",
    )
    .unwrap();

    let output = project.run(&["check", "--strict", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout_of(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["loaded"], 2);
    assert_eq!(report["findings"], serde_json::json!([]));
    let withheld = report["withheld"].as_array().unwrap();
    assert_eq!(withheld.len(), 1);
    assert!(PathBuf::from(withheld[0].as_str().unwrap()).ends_with(relative));

    let output = project.run(&["check", "--strict"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(stdout_of(&output).contains("[trust]"));

    grant(
        &project.home,
        &project.project,
        &[(path, digest(contents.as_bytes()))],
    )
    .unwrap();
    let output = project.run(&["check", "--strict", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout_of(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report.get("withheld").is_none(), "{report}");
}

#[test]
fn an_error_names_the_file_and_the_line() {
    let project = Project::new();
    let skill = ".atomcode/skills/bad/SKILL.md";
    project.write(
        skill,
        "---\nname: bad\ndescription: broken\n---\nRead [missing](references/missing.md).\n",
    );
    let output = project.run(&["check"]);
    let stdout = stdout_of(&output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{stdout}{}",
        stderr_of(&output)
    );
    assert!(stdout.contains("SKILL.md:5"), "{stdout}");
    assert!(stdout.contains("references/missing.md"), "{stdout}");
}

#[test]
fn a_warning_passes_unless_strict_is_set() {
    let project = Project::new();
    project.write(
        ".atomcode/skills/warn/SKILL.md",
        "---\nname: warn\ndescription: only a warning\nallowed-tools: Read, made_up_tool\n---\nbody\n",
    );
    let output = project.run(&["check"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout_of(&output));
    assert!(
        stdout_of(&output).contains("made_up_tool"),
        "{}",
        stdout_of(&output)
    );

    let strict = project.run(&["check", "--strict"]);
    assert_eq!(strict.status.code(), Some(1), "{}", stdout_of(&strict));
}

#[test]
fn an_explicit_path_works_outside_the_project_tree() {
    let project = Project::new();
    let elsewhere = project.project.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let skill = elsewhere.join("SKILL.md");
    std::fs::write(
        &skill,
        "---\nname: elsewhere\ndescription: x\n---\nRead [missing](references/nope.md).\n",
    )
    .unwrap();
    let output = project.run(&["check", skill.to_str().unwrap()]);
    let stdout = stdout_of(&output);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("referenced file does not exist"),
        "{stdout}"
    );
}

#[test]
fn json_prints_the_report() {
    let project = Project::new();
    valid_skill(&project, "good");
    let output = project.run(&["check", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout_of(&output));
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["checked"], 1);
    assert_eq!(value["loaded"], 1);
    assert_eq!(value["findings"], serde_json::json!([]));
}

#[test]
fn a_missing_explicit_path_is_an_error() {
    let project = Project::new();
    let missing = project.project.join("nope");
    let output = project.run(&["check", missing.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
    assert!(
        stdout_of(&output).contains("path does not exist"),
        "{}",
        stdout_of(&output)
    );
}

#[test]
fn a_flat_skill_file_is_checked_too() {
    let project = Project::new();
    let path = project.project.join("flat.md");
    std::fs::write(&path, "---\nname: flat\ndescription: x\n---\nbody\n").unwrap();
    let output = project.run(&["check", path.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout_of(&output));
    assert!(
        stdout_of(&output).contains("1 loaded"),
        "{}",
        stdout_of(&output)
    );
}

#[test]
fn file_bundle_and_default_scan_report_the_same_diagnostics() {
    let project = Project::new();
    let bundle = ".atomcode/skills/example";
    let file = ".atomcode/skills/example/SKILL.md";
    for (body, expect_code, expect_line) in [
        (
            "---\nname: Example Skill\nauto-load: bogus\n---\nbody\n",
            "warning",
            3,
        ),
        (
            "---\nname: example\nauto-load: debugging\nauto-load: off\n---\nbody\n",
            "warning",
            4,
        ),
        ("---\nname: example\n", "frontmatter", 1),
    ] {
        project.write(file, body);
        let mut baseline = None;
        for path in [None, Some(bundle), Some(file)] {
            let mut args = vec!["check", "--strict", "--json"];
            args.extend(path);
            let output = project.run(&args);
            assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["findings"][0]["code"], expect_code);
            assert_eq!(report["findings"][0]["line"], expect_line);
            if let Some(expected) = &baseline {
                assert_eq!(&report, expected);
            } else {
                baseline = Some(report);
            }
        }
    }
}

#[test]
fn malformed_or_missing_config_and_unreadable_extra_roots_fail() {
    let project = Project::new();
    project.write("broken.toml", "# 注释\r\n[skills]\r\nextra_dirs = ]\r\n");
    project.write(
        "extra.toml",
        "[skills]\nextra_dirs = [\"missing-skills\"]\n",
    );
    project.write("wrong-type.toml", "[skills]\nextra_dirs = 42\n");
    for config in [
        "broken.toml",
        "missing.toml",
        "extra.toml",
        "wrong-type.toml",
    ] {
        let output = project.run_with_config(Some(config), &["check", "--json"]);
        assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["findings"][0]["code"], "config");
        match config {
            "broken.toml" => assert_eq!(report["findings"][0]["line"], 3),
            "wrong-type.toml" => assert_eq!(report["findings"][0]["line"], 2),
            "missing.toml" => assert!(report["findings"][0]["line"].is_null()),
            _ => {}
        }
        assert_eq!(report["findings"][0]["severity"], "error");
    }
}

#[test]
fn an_invalid_provider_does_not_prevent_skills_from_being_checked() {
    let project = Project::new();
    let config = "[providers.bad]\nbase_url = false\n[skills]\nextra_dirs = [\"extra\"]\n";
    project.write("with-provider.toml", config);
    project.write("extra/example.md", "---\nname: example\n---\nbody\n");
    let path = project.project.join("with-provider.toml");
    assert!(atomcode_config::config::Config::load_strict(&path).is_err());

    let output =
        project.run_with_config(Some("with-provider.toml"), &["check", "--strict", "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout_of(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["checked"], 1);
    assert_eq!(report["loaded"], 1);
    assert_eq!(report["findings"], serde_json::json!([]));
    assert_eq!(std::fs::read_to_string(path).unwrap(), config);
}

#[test]
fn default_check_includes_installed_plugins_with_their_namespace() {
    let project = Project::new();
    project.write(
        ".atomcode/skills/demo/SKILL.md",
        "---\nname: demo\n---\nproject skill\n",
    );
    let plugins = project.home.join("plugins");
    let bundle = plugins.join("installed/market/probe/skills/demo");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(
        plugins.join("installed_plugins.json"),
        serde_json::json!({
            "version": 1,
            "plugins": {
                "probe@market": {
                    "marketplace": "market",
                    "plugin": "probe",
                    "plugin_dir": "installed/market/probe",
                    "installed_at": "now",
                    "scope": "user"
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        bundle.join("SKILL.md"),
        "---\nname: demo\n---\n[guide](references/guide.md)\n",
    )
    .unwrap();

    let output = project.run(&["check", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["checked"], 2);
    assert_eq!(report["loaded"], 2);
    assert_eq!(report["findings"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["findings"][0]["code"], "resource");
    assert!(
        std::path::Path::new(report["findings"][0]["path"].as_str().unwrap())
            .ends_with(bundle.join("SKILL.md"))
    );
}

#[test]
fn a_root_and_a_single_file_share_duplicate_detection() {
    let project = Project::new();
    project.write(
        "root/demo.md",
        "---\ndescription: displaced\nname: same\n---\nfirst\n",
    );
    project.write("other.md", "---\nname: same\n---\nsecond\n");
    let output = project.run(&["check", "--strict", "--json", "root", "other.md"]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["findings"][0]["code"], "override");
    assert_eq!(report["findings"][0]["line"], 3);
    // Compare components: the report spells the path with the platform's
    // separator, so a literal "root/demo.md" only ever matched on Unix.
    assert!(
        std::path::Path::new(report["findings"][0]["path"].as_str().unwrap())
            .ends_with(std::path::Path::new("root").join("demo.md"))
    );
}
