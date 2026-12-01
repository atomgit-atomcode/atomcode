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
        assert_cmd::Command::new(env!("CARGO_BIN_EXE_atomcode"))
            .env("ATOMCODE_HOME", &self.home)
            .env("HOME", &self.home)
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
