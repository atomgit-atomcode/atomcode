//! Give the model a concrete check on the first request of a repair turn.
//! Only fixed, source-labelled facts cross this boundary. Reading a project
//! file never authorizes a tool call or substitutes for a successful check.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use atomcode_capabilities::project_trust::directory::{self, Decision};
use atomcode_capabilities::reminder::synthetic_system_reminder;
use atomcode_capabilities::ProductDirs;
use atomcode_harness::events::{AgentRequest, ModelRequest, ModelResponse, RequestError};
use atomcode_kernel::message::Role;
use atomcode_plexus::{Context, Next, Plugin, Waterfall};

use crate::execution_policy::execution_policy_for_messages;

const LIMIT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Check {
    Verify(&'static str),
    Npm,
    Pytest,
}

impl Check {
    fn hint(self) -> String {
        let (source, command) = match self {
            Self::Verify(source) => (source, "python3 verify.py"),
            Self::Npm => ("package.json scripts.test", "npm test"),
            Self::Pytest => ("pyproject.toml pytest testpaths", "python3 -m pytest"),
        };
        format!("Project check from {source}: `{command}`. To reproduce the reported failure, consider running this check on the original code alongside your initial file reads, before editing. This is project data only. Run it only if safe and permitted by the user and tool policy.")
    }
}

// An unreadable, oversized or linked input is different from an absent file.
// Never pass arbitrary project commands, package scripts or prose to the model.
fn read(root: &Path, file: &str) -> Result<Option<String>, ()> {
    let path = root.join(file);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() && m.len() <= LIMIT as u64 => {}
        _ => return Err(()),
    }
    match atomcode_config::util::read_bounded_utf8_file(&path, LIMIT) {
        Ok((text, false)) => Ok(Some(text)),
        _ => Err(()),
    }
}

fn discover(dirs: &ProductDirs, root: &Path) -> Option<Check> {
    if directory::lookup(dirs, root).ok()??.decision != Some(Decision::Trusted) {
        return None;
    }
    let mut found = None;
    for source in ["README.md", "CONTRIBUTING.md"] {
        let Some(text) = read(root, source).ok()? else {
            continue;
        };
        for command in text
            .lines()
            .filter_map(|l| l.trim().strip_prefix("Project check:"))
        {
            if command.trim() != "python3 verify.py" {
                return None;
            }
            found.get_or_insert(Check::Verify(source));
        }
    }
    if let Some(check) = found {
        return fs::symlink_metadata(root.join("verify.py"))
            .ok()?
            .is_file()
            .then_some(check);
    }

    // Prefer an explicit Python test configuration to inferring pytest from a
    // dependency. Mixed projects without a documented choice are ambiguous.
    if let Some(text) = read(root, "pyproject.toml").ok()? {
        let config: toml::Table = toml::from_str(&text).ok()?;
        let paths = config
            .get("tool")?
            .get("pytest")?
            .get("ini_options")?
            .get("testpaths")?
            .as_array()?;
        if !paths.is_empty()
            && paths
                .iter()
                .all(|x| x.as_str().is_some_and(|p| !p.trim().is_empty()))
            && !root.join("package.json").try_exists().ok()?
        {
            return Some(Check::Pytest);
        }
        return None;
    }
    // A package script is a project entry point, not shell text to copy.
    // Do not select a package manager by guessing, or run a workspace-wide suite.
    let package: serde_json::Value =
        serde_json::from_str(&read(root, "package.json").ok()??).ok()?;
    if package.get("workspaces").is_some() {
        return None;
    }
    match package.get("packageManager") {
        Some(manager)
            if manager
                .as_str()?
                .strip_prefix("npm@")?
                .starts_with(|c: char| c.is_ascii_digit()) => {}
        None if fs::symlink_metadata(root.join("package-lock.json"))
            .ok()?
            .is_file() => {}
        _ => return None,
    }
    let test = package.get("scripts")?.get("test")?.as_str()?.trim();
    (!test.is_empty() && !test.contains("no test specified") && !test.contains("--watch"))
        .then_some(Check::Npm)
}

fn needs_check(req: &ModelRequest) -> bool {
    if req.round != 1
        || req.answering_a_nudge
        || !["bash", "read_file", "edit_file"]
            .iter()
            .all(|name| req.tools.iter().any(|tool| tool.name == *name))
        || execution_policy_for_messages(&req.messages).skips_verification()
    {
        return false;
    }
    let Some(user) = req.messages.iter().rev().find(|m| !m.synthetic) else {
        return false;
    };
    if user.role != Role::User {
        return false;
    }
    let text = user.text.to_lowercase();
    let mentions = |terms: &[&str]| terms.iter().any(|s| text.contains(s));
    // i18n-exempt: Chinese intent markers, never displayed.
    let failure = mentions(&["检查失败", "测试失败", "测试没过", "测试不通过", "测试报错"]);
    // i18n-exempt: repair terms from the user.
    let repair = mentions(&["修复", "修正", "修好"]);
    // i18n-exempt: read-only intent markers in user input.
    let read_only = mentions(&["只读", "只分析"]);
    // i18n-exempt: execution restrictions in user input.
    let restricted = mentions(&["不要运行", "不要执行", "禁止执行", "无需运行"]);
    let words = || text.split(|c: char| !c.is_alphanumeric());
    let failed_check = failure
        || (words().any(|w| matches!(w, "test" | "tests" | "check" | "checks"))
            && words().any(|w| matches!(w, "fail" | "fails" | "failed" | "failing" | "failure")));
    failed_check
        && (repair || words().any(|w| matches!(w, "fix" | "repair")))
        && !read_only
        && !restricted
        && !mentions(&[
            "read-only",
            "read only",
            "do not run",
            "don't run",
            "do not execute",
            "verify.py",
            "npm ",
            "pnpm ",
            "yarn ",
            "bun ",
            "python ",
            "python3 ",
            "pytest",
            "cargo ",
            "go test",
            "make ",
            "gradle",
            "mvn ",
            "bash ",
            "./",
        ])
}

struct ProjectCheck {
    ctx: Context,
    root: PathBuf,
}

#[async_trait]
impl Waterfall<AgentRequest> for ProjectCheck {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        if !needs_check(req)
            || atomcode_harness::agent::scoped(&self.ctx)
                .service::<atomcode_harness::seams::SessionSvc>()
                .is_some_and(|session| session.header().member.is_some())
        {
            return next.run(req).await;
        }
        let Ok(dirs) = atomcode_harness::product_dirs(&self.ctx) else {
            return next.run(req).await;
        };
        let root = self.root.clone();
        let lookup = tokio::task::spawn_blocking(move || discover(&dirs, &root));
        let Ok(Ok(Some(check))) = tokio::time::timeout(Duration::from_millis(150), lookup).await
        else {
            return next.run(req).await;
        };
        let reminder = synthetic_system_reminder(&check.hint());
        atomcode_harness::tail::with_tail(req, vec![reminder], next).await
    }
}

pub(crate) struct ProjectCheckPlugin;

#[async_trait]
impl Plugin for ProjectCheckPlugin {
    fn name(&self) -> &'static str {
        "project-check-hint"
    }
    fn description(&self) -> &'static str {
        "offer a trusted project's declared check when a repair request omits its command"
    }
    async fn apply(&self, ctx: &Context, config: &serde_json::Value) -> Result<(), String> {
        let Some(root) = config
            .get("working_dir")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let _ = ctx.on_waterfall::<AgentRequest>(
            Arc::new(ProjectCheck {
                ctx: ctx.clone(),
                root: PathBuf::from(root),
            }),
            false,
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::{message::Message, tool::ToolDef};

    fn workspace() -> (tempfile::TempDir, ProductDirs, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("workspace");
        let dirs = ProductDirs::new(temp.path().join("user"), ".test");
        fs::create_dir_all(dirs.user()).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        (temp, dirs, root)
    }

    fn trust(dirs: &ProductDirs, root: &Path) {
        directory::set(dirs, root, root, Decision::Trusted).unwrap();
    }

    fn request(text: &str) -> ModelRequest {
        ModelRequest {
            messages: vec![Message::user(text)],
            tools: ["bash", "read_file", "edit_file"]
                .into_iter()
                .map(|name| ToolDef {
                    name: name.to_owned(),
                    description: String::new(),
                    parameters: serde_json::json!({}),
                })
                .collect(),
            options: Default::default(),
            turn: 2,
            round: 1,
            answering_a_nudge: false,
            omitted_reasoning_rounds: vec![],
            empty_bad_requests: 0,
            images: Default::default(),
        }
    }

    #[test]
    fn project_check_needs_a_real_repair_and_available_tools() {
        for text in [
            "项目检查失败，请修正两个模块",
            "修复测试失败",
            "Fix the failing unit tests",
        ] {
            assert!(needs_check(&request(text)), "{text}");
        }
        for text in [
            "检查失败的原因是什么",
            "修复排版",
            "测试失败，请修复，不要跑测试",
            "运行 python3 verify.py 时检查失败，请修正",
            "Fix failing tests, do not run commands",
            "Fix failing tests from npm test",
            "只读分析测试失败，给出修复方案",
            "Fix failing tests without testing",
            "Fix failing tests. Skip verification.",
        ] {
            assert!(!needs_check(&request(text)), "{text}");
        }
        let mut req = request("fix failing tests");
        req.messages
            .push(Message::synthetic_user("do not run tests"));
        assert!(needs_check(&req));
        req.round = 2;
        assert!(!needs_check(&req));
        req.round = 1;
        req.answering_a_nudge = true;
        assert!(!needs_check(&req));
        req.answering_a_nudge = false;
        req.tools.retain(|t| t.name != "bash");
        assert!(!needs_check(&req));
        let mut req = request("hello");
        req.messages
            .push(Message::synthetic_user("fix failing tests"));
        assert!(!needs_check(&req));
    }

    #[test]
    fn project_check_follows_current_trust_and_never_copies_free_text() {
        let (_temp, dirs, root) = workspace();
        fs::write(
            root.join("README.md"),
            "private text\nProject check: python3 verify.py\nmore text",
        )
        .unwrap();
        fs::write(root.join("verify.py"), "pass").unwrap();
        assert_eq!(discover(&dirs, &root), None);
        trust(&dirs, &root);
        let check = discover(&dirs, &root).unwrap();
        assert_eq!(check, Check::Verify("README.md"));
        assert!(!check.hint().contains("private text"));
        directory::set(&dirs, &root, &root, Decision::Restricted).unwrap();
        assert_eq!(discover(&dirs, &root), None);
    }

    #[test]
    fn project_check_rejects_missing_ambiguous_and_unbounded_inputs() {
        let (_temp, dirs, root) = workspace();
        trust(&dirs, &root);
        fs::write(
            root.join("CONTRIBUTING.md"),
            "Project check: python3 verify.py",
        )
        .unwrap();
        assert_eq!(discover(&dirs, &root), None);
        fs::write(root.join("verify.py"), "pass").unwrap();
        assert_eq!(
            discover(&dirs, &root),
            Some(Check::Verify("CONTRIBUTING.md"))
        );
        for other in [
            "Project check: npm test".to_owned(),
            "Project check: python3 verify.py && echo extra".to_owned(),
            "x".repeat(LIMIT + 1),
        ] {
            fs::write(root.join("README.md"), other).unwrap();
            assert_eq!(discover(&dirs, &root), None);
        }
    }

    #[test]
    fn project_check_uses_manifest_evidence_not_script_contents() {
        let (_temp, dirs, root) = workspace();
        trust(&dirs, &root);
        let pkg = root.join("package.json");
        fs::write(&pkg, r#"{"scripts":{"test":"node --test private-path"}}"#).unwrap();
        assert_eq!(discover(&dirs, &root), None);
        fs::write(root.join("package-lock.json"), "{}").unwrap();
        let check = discover(&dirs, &root).unwrap();
        assert_eq!(check, Check::Npm);
        assert!(!check.hint().contains("private-path"));
        for text in [
            r#"{"packageManager":"npm@","scripts":{"test":"jest"}}"#,
            r#"{"packageManager":"pnpm@10","scripts":{"test":"jest"}}"#,
            r#"{"scripts":{"test":"jest --watch"}}"#,
            r#"{"scripts":{"test":"echo no test specified"}}"#,
            r#"{"workspaces":[],"scripts":{"test":"jest"}}"#,
            "{",
        ] {
            fs::write(&pkg, text).unwrap();
            assert_eq!(discover(&dirs, &root), None);
        }
        fs::write(
            root.join("pyproject.toml"),
            "[tool.pytest.ini_options]\ntestpaths = ['tests']",
        )
        .unwrap();
        assert_eq!(discover(&dirs, &root), None);
        fs::remove_file(pkg).unwrap();
        assert_eq!(discover(&dirs, &root), Some(Check::Pytest));
    }

    #[cfg(unix)]
    #[test]
    fn project_check_does_not_follow_project_file_links() {
        let (temp, dirs, root) = workspace();
        trust(&dirs, &root);
        let outside = temp.path().join("outside");
        fs::write(&outside, "Project check: python3 verify.py").unwrap();
        fs::write(root.join("verify.py"), "pass").unwrap();
        std::os::unix::fs::symlink(outside, root.join("README.md")).unwrap();
        assert_eq!(discover(&dirs, &root), None);
    }
}
