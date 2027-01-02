//! Product approval for broad staging and the actual index a commit would use.
//! Read-only inspection belongs to capabilities; this row owns no Git state.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use atomcode_capabilities::tools::bash::failed_exit;
use atomcode_capabilities::tools::git_index;
use atomcode_capabilities::tools::git_index::ReviewRefusal;
use atomcode_capabilities::world::ShellDialect;
use atomcode_harness::events::{
    Authorization, ToolBatch, ToolExec, ToolsExecute, ToolsExecuteBatch,
};
use atomcode_harness::seams::{
    ApprovalSvc, Decision, FsSvc, SessionSvc, ShellSvc, ToolDriverSvc, ToolsSvc, NEVER_GRANT,
};
use atomcode_kernel::tool::{RiskLevel, Tool, ToolCall, ToolContext, ToolResult};
use atomcode_plexus::{BeforeWaterfall, Context, Next, Plugin, Waterfall};
use serde_json::Value;

/// Only show known operation names. Even a short command can contain a
/// credential in a URL, message, comment or environment assignment.
fn review_hint(reason: ReviewRefusal) -> &'static str {
    match reason {
        ReviewRefusal::Compound => "Git index review requires a standalone literal git command. Run each requested git command as a separate standalone invocation. If both staging and committing were requested, run git add with explicit paths first, then git commit. Use git -C <directory> instead of cd && git.",
        ReviewRefusal::StageOptions => "Git index review cannot preview these git add options. Use a single reviewable git command with explicit paths. If partial staging is required, ask the user to stage the intended changes manually.",
        ReviewRefusal::CommitOptions => "Git index review cannot preview these git commit arguments. Check that the staged changes match the requested scope before committing the index separately. If the scope differs, ask the user how to proceed.",
        ReviewRefusal::Dynamic => "Git index review requires a literal git command without dynamic expansion.",
        ReviewRefusal::Standalone => "Git index review requires a standalone literal git command. Use git -C <directory> instead of cd && git, or -F <file> instead of a heredoc.",
        ReviewRefusal::Unsupported(reason) => reason,
    }
}

struct ReviewTool {
    inner: Arc<dyn Tool>,
    name: String,
}
#[async_trait]
impl Tool for ReviewTool {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        self.inner.description()
    }
    fn parameters_schema(&self) -> Value {
        self.inner.parameters_schema()
    }
    fn risk(&self, _: &str) -> RiskLevel {
        RiskLevel::Risky
    }
    fn always_grant_scope(&self, _: &str) -> String {
        NEVER_GRANT.into()
    }
    fn allow_all_group(&self, _: &str) -> Option<String> {
        None
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        self.inner.execute(args, ctx).await
    }
}

struct GitIndexGate {
    ctx: Context,
    written: Mutex<HashMap<String, git_index::WrittenFiles>>,
    responses: Mutex<HashMap<String, Response>>,
}

/// The calls of the response being carried out, and which of them are known to have
/// worked. The model sends `git add` and `git commit` together, before it can see how
/// the first one went.
#[derive(Default)]
struct Response {
    calls: Vec<ToolCall>,
    worked: HashSet<String>,
}

impl GitIndexGate {
    fn session(&self) -> Option<String> {
        atomcode_harness::agent::scoped(&self.ctx)
            .service::<SessionSvc>()
            .map(|session| session.id().to_owned())
    }

    fn writes(&self) -> git_index::WrittenFiles {
        let Some(session) = self.session() else {
            return Default::default();
        };
        self.written
            .lock()
            .expect("write evidence poisoned")
            .entry(session)
            .or_default()
            .clone()
    }

    fn with_response<T>(&self, read: impl FnOnce(&mut Response) -> T) -> T {
        let session = self.session().unwrap_or_default();
        let mut responses = self.responses.lock().expect("responses poisoned");
        read(responses.entry(session).or_default())
    }

    /// Whether a call ahead of `commit` in its response was to stage something and is
    /// not known to have done so: it failed, was refused or declined, or runs in the
    /// background. What the index holds then is not what this commit was written for.
    fn staging_is_unproven(&self, commit: &str, dialect: ShellDialect) -> bool {
        self.with_response(|response| {
            let ahead = response.calls.iter().position(|call| call.id == commit);
            response.calls[..ahead.unwrap_or(0)].iter().any(|call| {
                !response.worked.contains(&call.id)
                    && shell_command(call).is_some_and(|command| {
                        // A command this review cannot read was refused by it.
                        !matches!(
                            git_index::classify_for_review(&command, dialect_of(call, dialect)),
                            Ok(None)
                                | Ok(Some(git_index::Plan {
                                    operation: git_index::Operation::Commit,
                                    ..
                                }))
                        )
                    })
            })
        })
    }
}

fn dialect_of(call: &ToolCall, shell: ShellDialect) -> ShellDialect {
    if atomcode_capabilities::tools::powershell::is_powershell_tool(&call.name) {
        ShellDialect::PowerShell
    } else {
        shell
    }
}

/// The command of a call that runs one.
fn shell_command(call: &ToolCall) -> Option<String> {
    if !matches!(call.name.as_str(), "bash" | "bash_start")
        && !atomcode_capabilities::tools::powershell::is_powershell_tool(&call.name)
    {
        return None;
    }
    let arguments = serde_json::from_str::<Value>(&call.arguments).ok()?;
    Some(arguments.get("command")?.as_str()?.to_owned())
}

/// Whether a result shows that its command worked. `is_error` is about the tool, so a
/// command that failed is told by its exit code. Behind a filter that code is the
/// filter's, and then only the silence of a `git add` that worked will do.
fn command_worked(call: &ToolCall, result: &ToolResult) -> bool {
    !result.is_error
        && failed_exit(&result.content).is_none()
        && (result.content.starts_with("(no output)")
            || shell_command(call).is_none_or(|command| !command.contains('|')))
}

/// The native tools that write files and say what they wrote.
fn writes_files(tool: &str) -> bool {
    matches!(
        tool,
        "write_file" | "edit_file" | "search_replace" | "apply_patch"
    )
}

/// The calls that change files through a program or an agent of their own, and are
/// over when they return. What a background command does later is not followed.
fn runs_programs(tool: &str) -> bool {
    matches!(tool, "bash" | "pwsh" | "task") || tool.starts_with("subagent_")
}

#[async_trait]
impl Waterfall<ToolsExecute> for GitIndexGate {
    fn should_wrap(&self, exec: &ToolExec) -> bool {
        writes_files(&exec.call.name) || runs_programs(&exec.call.name)
    }

    fn keeps_result(&self) -> bool {
        true
    }

    async fn handle(&self, exec: &mut ToolExec, next: Next<'_, ToolsExecute>) -> ToolResult {
        let writes = self.writes();
        if writes_files(&exec.call.name) {
            return writes.track(next.run(exec)).await;
        }
        // What changes while a read-only delegate runs was changed by somebody else.
        let read_only = self
            .ctx
            .service::<ToolsSvc>()
            .and_then(|tools| tools.get(&exec.call.name))
            .is_some_and(|tool| tool.read_only_hint());
        let result = match self.ctx.service::<FsSvc>().filter(|_| !read_only) {
            Some(world) => writes.follow(&*world, next.run(exec)).await,
            None => next.run(exec).await,
        };
        if command_worked(&exec.call, &result) {
            self.with_response(|response| response.worked.insert(exec.call.id.clone()));
        }
        result
    }
}

#[async_trait]
impl Waterfall<ToolsExecuteBatch> for GitIndexGate {
    fn keeps_result(&self) -> bool {
        true
    }

    async fn handle(
        &self,
        batch: &mut ToolBatch,
        next: Next<'_, ToolsExecuteBatch>,
    ) -> Vec<ToolResult> {
        self.with_response(|response| {
            *response = Response {
                calls: batch.calls.clone(),
                worked: HashSet::new(),
            }
        });
        next.run(batch).await
    }
}

#[async_trait]
impl BeforeWaterfall<ToolsExecute> for GitIndexGate {
    async fn before(&self, exec: &mut ToolExec) -> Option<ToolResult> {
        let powershell =
            atomcode_capabilities::tools::powershell::is_powershell_tool(&exec.call.name);
        let command = shell_command(&exec.call)?;
        let world = self.ctx.service::<ShellSvc>();
        let native = world
            .as_ref()
            .map_or(ShellDialect::Bash, |shell| shell.dialect());
        let dialect = dialect_of(&exec.call, native);
        let refuse = |reason: &str| {
            Some(ToolResult {
                call_id: exec.call.id.clone(),
                content: format!("Refused: {reason}"),
                is_error: true,
                images: vec![],
            })
        };
        let plan = match git_index::classify_for_review(&command, dialect) {
            Ok(None) => return None,
            Ok(Some(plan)) => plan,
            Err(reason) => return refuse(&format!("{}: {}", exec.call.name, review_hint(reason))),
        };
        if matches!(plan.operation, git_index::Operation::Commit)
            && self.staging_is_unproven(&exec.call.id, native)
        {
            return refuse("nothing was committed: a git add before this in the same response is not known to have worked, so the index may not hold what this commit is for. Look at its result, stage again, then commit.");
        }
        let Some(mut shell) = world else {
            return refuse("Git index inspection is unavailable; no command was executed.");
        };
        if powershell {
            let Some(native) = shell.powershell().await else {
                return refuse("PowerShell is unavailable in this execution world.");
            };
            shell = native;
        }
        let writes = self.writes();
        let review = match git_index::inspect_with_writes(
            &*shell,
            &plan,
            &exec.working_dir,
            &writes,
        )
        .await
        {
            Ok(None) => return None,
            Ok(Some(review)) => review,
            Err(reason) => return refuse(&reason),
        };
        let (Some(policy), Some(tools)) = (
            self.ctx.service::<ApprovalSvc>(),
            self.ctx.service::<ToolsSvc>(),
        ) else {
            return refuse("Git index review requires an approval policy.");
        };
        let Some(tool) = tools.get(&exec.call.name) else {
            return refuse("Shell tool is unavailable.");
        };
        // Auto can allow without displaying an approval card. Keep the
        // diagnostic visible without changing the user's approval policy.
        if let (Some(warning), Some(driver), Some(session)) = (
            &review.write_warning,
            self.ctx.service::<ToolDriverSvc>(),
            atomcode_harness::agent::scoped(&self.ctx).service::<SessionSvc>(),
        ) {
            driver
                .progress(session.id(), &exec.call.id)
                .emit(warning.clone());
        }
        // A previous rule/grant does not approve this particular index. Auto's
        // explicit bypass policy still owns its normal decision.
        let asking: Arc<dyn Tool> = Arc::new(ReviewTool {
            name: format!("{} — {}", tool.name(), review.summary),
            inner: tool,
        });
        if let Decision::Deny(why) = policy.decide(&exec.call, &asking).await {
            return refuse(&why);
        }
        // The fingerprint covers the repository, HEAD, the full staged diff
        // (including blob IDs) and bulk staging candidates. Do not read blobs
        // again here: a diagnostic probe's time budget is not Git state.
        match git_index::inspect(&*shell, &plan, &exec.working_dir).await {
            Ok(Some(current)) if current.fingerprint == review.fingerprint => {}
            _ => return refuse("Git index or staging candidates changed during review. Inspect the changes and retry for fresh approval."),
        }
        exec.authorization = Authorization::ByPerson;
        None
    }
}

pub struct GitIndexPlugin;
#[async_trait]
impl Plugin for GitIndexPlugin {
    fn name(&self) -> &'static str {
        "tool-git-index-review"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools", "shell"]
    }
    fn uses(&self) -> &'static [&'static str] {
        &["approval", "tool-driver", "fs"]
    }
    fn description(&self) -> &'static str {
        "review bulk staging and the current Git index before committing"
    }
    async fn apply(&self, ctx: &Context, _: &Value) -> Result<(), String> {
        let gate = Arc::new(GitIndexGate {
            ctx: ctx.clone(),
            written: Mutex::default(),
            responses: Mutex::default(),
        });
        let _ = ctx.on_waterfall::<ToolsExecuteBatch>(gate.clone(), true);
        let _ = ctx.on_before_waterfall::<ToolsExecute>(gate.clone(), true);
        let _ = ctx.on_waterfall::<ToolsExecute>(gate.clone(), false);
        let _ = ctx.on_emit::<atomcode_harness::events::AgentRemoved>(
            move |agent: &atomcode_harness::events::AgentChange| {
                gate.written
                    .lock()
                    .expect("write evidence poisoned")
                    .remove(&agent.session);
                gate.responses
                    .lock()
                    .expect("responses poisoned")
                    .remove(&agent.session);
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_harness::seams::{ApprovalPolicy, ToolBox};
    use atomcode_kernel::tool::ToolCall;
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};
    use std::path::{Path, PathBuf};

    struct Bash(&'static str);
    #[async_trait]
    impl Tool for Bash {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "test shell"
        }
        fn parameters_schema(&self) -> Value {
            serde_json::json!({})
        }
        fn allow_all_group(&self, _: &str) -> Option<String> {
            Some("all-bash".into())
        }
        fn read_only_hint(&self) -> bool {
            self.0 == "subagent_reader"
        }
        async fn execute(&self, _: &str, _: &ToolContext) -> ToolResult {
            unreachable!()
        }
    }
    struct Policy {
        seen: Mutex<Vec<String>>,
        change: Option<PathBuf>,
        deny: bool,
    }
    #[async_trait]
    impl ApprovalPolicy for Policy {
        async fn decide(&self, _: &ToolCall, tool: &Arc<dyn Tool>) -> Decision {
            assert_eq!(tool.always_grant_scope("{}"), NEVER_GRANT);
            assert_eq!(tool.allow_all_group("{}"), None);
            self.seen.lock().unwrap().push(tool.name().into());
            if let Some(root) = &self.change {
                std::fs::write(root.join("user.txt"), "edited during approval").unwrap();
                git(root, &["add", "--", "user.txt"]);
            }
            if self.deny {
                Decision::Deny("user denied".into())
            } else {
                Decision::Allow
            }
        }
    }
    fn git(root: &Path, argv: &[&str]) {
        let out = std::process::Command::new("git")
            .current_dir(root)
            .args(argv)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    async fn run_in(
        root: &Path,
        command: &str,
        authorization: Authorization,
        policy: Option<Arc<Policy>>,
        dialect: atomcode_capabilities::world::ShellDialect,
        tool_name: &'static str,
    ) -> ToolResult {
        let app = App::new(
            PluginRegistry::new(),
            ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let tools = Arc::new(ToolBox::default());
        tools.register(Arc::new(Bash(tool_name))).unwrap();
        let _ = ctx.provide::<ToolsSvc>(tools).unwrap();
        let _ = ctx
            .provide::<ShellSvc>(Arc::new(NativeWorld(dialect)))
            .unwrap();
        if let Some(policy) = policy {
            let _ = ctx.provide::<ApprovalSvc>(policy).unwrap();
        }
        GitIndexPlugin.apply(&ctx, &Value::Null).await.unwrap();
        let mut exec = ToolExec {
            call: ToolCall {
                id: "call".into(),
                name: tool_name.into(),
                arguments: serde_json::json!({"command":command}).to_string(),
            },
            turn: 1,
            round: 1,
            authorization,
            working_dir: root.into(),
        };
        ctx.waterfall_with_result_wrappers::<ToolsExecute, _>(&mut exec, |_, wraps_result| {
            assert!(
                !wraps_result,
                "Git index approval must finish before the terminal"
            );
            Box::pin(async {
                ToolResult {
                    content: "executed".into(),
                    ..Default::default()
                }
            })
        })
        .await
    }
    struct NativeWorld(atomcode_capabilities::world::ShellDialect);
    #[async_trait]
    impl atomcode_capabilities::world::Shell for NativeWorld {
        fn describe(&self) -> String {
            "native test world without Bash".into()
        }
        fn dialect(&self) -> atomcode_capabilities::world::ShellDialect {
            self.0
        }
        async fn powershell(&self) -> Option<Arc<dyn atomcode_capabilities::world::Shell>> {
            Some(Arc::new(Self(
                atomcode_capabilities::world::ShellDialect::PowerShell,
            )))
        }
        async fn spawn(
            &self,
            _: &str,
            _: &atomcode_capabilities::world::SpawnOptions,
        ) -> Result<
            Arc<dyn atomcode_capabilities::world::Process>,
            atomcode_capabilities::world::SpawnError,
        > {
            panic!("Git inspection must not start a shell")
        }
        async fn spawn_program(
            &self,
            program: &str,
            arguments: &[String],
            options: &atomcode_capabilities::world::SpawnOptions,
        ) -> Result<
            Arc<dyn atomcode_capabilities::world::Process>,
            atomcode_capabilities::world::SpawnError,
        > {
            atomcode_capabilities::world::Shell::spawn_program(
                &atomcode_capabilities::world::LocalShell,
                program,
                arguments,
                options,
            )
            .await
        }
    }
    async fn run(
        root: &Path,
        command: &str,
        authorization: Authorization,
        policy: Option<Arc<Policy>>,
    ) -> ToolResult {
        run_in(
            root,
            command,
            authorization,
            policy,
            atomcode_capabilities::world::ShellDialect::Bash,
            "bash",
        )
        .await
    }
    #[tokio::test]
    async fn cmd_and_powershell_review_index_without_git_bash() {
        use atomcode_capabilities::world::ShellDialect;
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("user.txt"), "original").unwrap();
        git(root.path(), &["add", "--", "user.txt"]);
        for (dialect, tool, command) in [
            (ShellDialect::Cmd, "bash", "git commit -m \"fix\""),
            (ShellDialect::Cmd, "bash_start", "git add -A"),
            (ShellDialect::Cmd, "pwsh", "& git commit -m 'fix'"),
            (ShellDialect::Cmd, "pwsh_start", "git add -A"),
        ] {
            let policy = Arc::new(Policy {
                seen: Mutex::new(vec![]),
                change: None,
                deny: false,
            });
            let result = run_in(
                root.path(),
                command,
                Authorization::No,
                Some(policy.clone()),
                dialect,
                tool,
            )
            .await;
            assert_eq!(result.content, "executed", "{tool}: {}", result.content);
            assert!(policy.seen.lock().unwrap()[0].contains("user.txt"));
        }
    }
    #[cfg(unix)]
    fn real_bash() -> atomcode_capabilities::tools::BashTool {
        use atomcode_capabilities::tools::sensitive_path::SensitivePaths;
        atomcode_capabilities::tools::BashTool::new(SensitivePaths::new(
            Path::new("/nonexistent/.atomcode"),
            ".atomcode",
        ))
    }

    /// What `git add` and `git commit` of one response leave behind, run by the real
    /// shell in a repository that already has `old.txt` staged.
    #[cfg(unix)]
    async fn stage_then_commit(stage: &str, deny: bool, apart: bool) -> (String, usize) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["config", "user.name", "test"]);
        git(&root, &["config", "user.email", "test@example.test"]);
        std::fs::write(root.join("old.txt"), "old").unwrap();
        git(&root, &["add", "--", "old.txt"]);
        std::fs::write(root.join("new.txt"), "new").unwrap();
        let app = App::new(
            PluginRegistry::new(),
            ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let tools = Arc::new(ToolBox::default());
        tools.register(Arc::new(real_bash())).unwrap();
        let _ = ctx.provide::<ToolsSvc>(tools).unwrap();
        let shell = Arc::new(atomcode_capabilities::world::LocalShell);
        let _ = ctx.provide::<ShellSvc>(shell).unwrap();
        let policy = Arc::new(Policy {
            seen: Mutex::default(),
            change: None,
            deny,
        });
        let _ = ctx.provide::<ApprovalSvc>(policy).unwrap();
        GitIndexPlugin.apply(&ctx, &Value::Null).await.unwrap();
        let call = |id: &str, command: &str| ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: serde_json::json!({ "command": command }).to_string(),
        };
        let calls = vec![call("stage", stage), call("commit", "git commit -q -m fix")];
        let mut said = String::new();
        for calls in calls.chunks(if apart { 1 } else { 2 }) {
            let mut batch = ToolBatch {
                calls: calls.to_vec(),
                turn: 1,
                step: 1,
                working_dir: root.clone(),
                cancel: Default::default(),
            };
            let results = ctx
                .waterfall::<ToolsExecuteBatch, _>(&mut batch, |batch| {
                    let ctx = ctx.clone();
                    Box::pin(async move {
                        let mut results = Vec::new();
                        for call in batch.calls.clone() {
                            let mut exec = ToolExec {
                                call,
                                turn: batch.turn,
                                round: batch.step,
                                authorization: Authorization::No,
                                working_dir: batch.working_dir.clone(),
                            };
                            let run = ctx.waterfall::<ToolsExecute, _>(&mut exec, |exec| {
                                Box::pin(async move {
                                    let tool_ctx = ToolContext {
                                        working_dir: exec.working_dir.clone(),
                                        cancel: Default::default(),
                                        progress: atomcode_kernel::tool::ProgressSink::noop(),
                                        requester: None,
                                    };
                                    let tool = real_bash();
                                    tool.execute(&exec.call.arguments, &tool_ctx).await
                                })
                            });
                            results.push(run.await);
                        }
                        results
                    })
                })
                .await;
            said = results.last().unwrap().content.clone();
        }
        let committed = std::process::Command::new("git")
            .current_dir(&root)
            .args(["ls-tree", "--name-only", "HEAD"])
            .output()
            .unwrap();
        let files = String::from_utf8_lossy(&committed.stdout).lines().count();
        (said, files)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_commit_goes_ahead_only_behind_staging_that_worked() {
        for stage in [
            "git add new.txt",
            "git add new.txt && git diff --cached --stat",
            "git add new.txt 2>&1 | tail -3",
        ] {
            let (said, files) = stage_then_commit(stage, false, false).await;
            assert_eq!(files, 2, "{stage}: {said}");
        }
        for (stage, deny) in [
            ("git add missing.txt", false),
            // The filter's exit code is 0, whatever happened ahead of it.
            ("git add missing.txt 2>&1 | tail -3", false),
            // Refused by this review, and declined by the person.
            ("git add new.txt; npm test", false),
            ("git add -A", true),
        ] {
            let (said, files) = stage_then_commit(stage, deny, false).await;
            assert!(said.contains("nothing was committed"), "{stage}: {said}");
            assert_eq!(files, 0, "{stage}: what was staged before was committed");
        }
        // Sent after the failure was seen, it is the model's own decision again.
        let (said, files) = stage_then_commit("git add missing.txt", false, true).await;
        assert_eq!(files, 1, "{said}");
    }

    #[tokio::test]
    async fn native_file_tools_surface_mixed_hunks_in_the_commit_approval() {
        use atomcode_capabilities::tools::{EditFileTool, WriteFileTool};
        use atomcode_harness::session::SessionLog;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        let app = App::new(
            PluginRegistry::new(),
            ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let tools = Arc::new(ToolBox::default());
        tools.register(Arc::new(Bash("bash"))).unwrap();
        let _ = ctx.provide::<ToolsSvc>(tools).unwrap();
        let _ = ctx
            .provide::<ShellSvc>(Arc::new(atomcode_capabilities::world::LocalShell))
            .unwrap();
        let _ = ctx
            .provide::<SessionSvc>(Arc::new(SessionLog::new("lead")))
            .unwrap();
        let policy = Arc::new(Policy {
            seen: Mutex::default(),
            change: None,
            deny: false,
        });
        let _ = ctx.provide::<ApprovalSvc>(policy.clone()).unwrap();
        GitIndexPlugin.apply(&ctx, &Value::Null).await.unwrap();
        let mut exec = ToolExec {
            call: ToolCall {
                id: "native".into(),
                name: "write_file".into(),
                arguments: String::new(),
            },
            turn: 1,
            round: 1,
            authorization: Authorization::No,
            working_dir: root.clone(),
        };
        for (tool, args) in [
            (
                Arc::new(WriteFileTool::default()) as Arc<dyn Tool>,
                serde_json::json!({"file_path":"a","content":"ours"}),
            ),
            (
                Arc::new(WriteFileTool::default()),
                serde_json::json!({"file_path":"b","content":"old"}),
            ),
            (
                Arc::new(EditFileTool::default()),
                serde_json::json!({"file_path":"b","old_string":"old","new_string":"updated"}),
            ),
        ] {
            exec.call.name = tool.name().into();
            exec.call.arguments = args.to_string();
            let result = ctx
                .waterfall::<ToolsExecute, _>(&mut exec, move |exec| {
                    let tool = tool.clone();
                    Box::pin(async move {
                        let tool_ctx = ToolContext {
                            working_dir: exec.working_dir.clone(),
                            cancel: Default::default(),
                            progress: atomcode_kernel::tool::ProgressSink::noop(),
                            requester: None,
                        };
                        tool.execute(&exec.call.arguments, &tool_ctx).await
                    })
                })
                .await;
            assert!(!result.is_error, "{}", result.content);
        }
        std::fs::write(root.join("a"), "ours plus another hunk").unwrap();
        std::fs::write(root.join("b"), "old").unwrap();
        git(&root, &["add", "--", "a", "b"]);
        exec.call.name = "bash".into();
        exec.call.arguments = serde_json::json!({"command":"git commit -m reviewed"}).to_string();
        let result = ctx
            .waterfall::<ToolsExecute, _>(&mut exec, |exec| {
                assert!(matches!(exec.authorization, Authorization::ByPerson));
                Box::pin(async { ToolResult::default() })
            })
            .await;
        assert!(!result.is_error, "{}", result.content);
        let seen = policy.seen.lock().unwrap();
        assert!(seen[0].contains("2 file(s): \"a\", \"b\""), "{seen:?}");
        assert!(!seen[0].contains("another hunk"));
    }

    /// The warning is about somebody else's edits. What the agent's own calls leave
    /// behind, through any tool, is its own content.
    #[tokio::test]
    async fn the_agents_own_later_changes_are_not_reported_as_somebody_elses() {
        use atomcode_capabilities::tools::{SearchReplaceTool, WriteFileTool};
        use atomcode_harness::session::SessionLog;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        // What Git for Windows sets: a CRLF file is stored with LF.
        git(&root, &["config", "core.autocrlf", "true"]);
        let app = App::new(
            PluginRegistry::new(),
            ConfigTree::from_layers(Vec::new()).unwrap(),
        );
        let ctx = app.context();
        let tools = Arc::new(ToolBox::default());
        for tool in ["bash", "subagent_codex", "subagent_reader"] {
            tools.register(Arc::new(Bash(tool))).unwrap();
        }
        let _ = ctx.provide::<ToolsSvc>(tools).unwrap();
        let _ = ctx
            .provide::<ShellSvc>(Arc::new(atomcode_capabilities::world::LocalShell))
            .unwrap();
        let _ = ctx
            .provide::<FsSvc>(Arc::new(atomcode_capabilities::world::LocalFs::unfenced()))
            .unwrap();
        let _ = ctx
            .provide::<SessionSvc>(Arc::new(SessionLog::new("lead")))
            .unwrap();
        let policy = Arc::new(Policy {
            seen: Mutex::default(),
            change: None,
            deny: false,
        });
        let _ = ctx.provide::<ApprovalSvc>(policy.clone()).unwrap();
        GitIndexPlugin.apply(&ctx, &Value::Null).await.unwrap();
        let exec = |name: &str, arguments: Value| ToolExec {
            call: ToolCall {
                id: "call".into(),
                name: name.into(),
                arguments: arguments.to_string(),
            },
            turn: 1,
            round: 1,
            authorization: Authorization::No,
            working_dir: root.clone(),
        };
        let native = |tool: Arc<dyn Tool>, arguments: Value| {
            let mut exec = exec(tool.name(), arguments);
            let ctx = ctx.clone();
            async move {
                let result = ctx
                    .waterfall::<ToolsExecute, _>(&mut exec, move |exec| {
                        let tool = tool.clone();
                        Box::pin(async move {
                            let tool_ctx = ToolContext {
                                working_dir: exec.working_dir.clone(),
                                cancel: Default::default(),
                                progress: atomcode_kernel::tool::ProgressSink::noop(),
                                requester: None,
                            };
                            tool.execute(&exec.call.arguments, &tool_ctx).await
                        })
                    })
                    .await;
                assert!(!result.is_error, "{}", result.content);
            }
        };
        // A call that runs a program, which writes `files` before it returns.
        let program = |name: &'static str, files: &'static [(&'static str, &'static str)]| {
            let mut exec = exec(name, serde_json::json!({"command": "make fmt"}));
            let (ctx, root) = (ctx.clone(), root.clone());
            async move {
                ctx.waterfall_with_result_wrappers::<ToolsExecute, _>(&mut exec, |_, wraps| {
                    assert!(!wraps, "{name}: its live output must keep flowing");
                    for (file, content) in files {
                        std::fs::write(root.join(file), content).unwrap();
                    }
                    Box::pin(async { ToolResult::default() })
                })
                .await;
            }
        };
        let dirs = atomcode_capabilities::ProductDirs::new(root.join(".user"), ".product");
        for file in [
            "replaced",
            "formatted",
            "delegated",
            "removed",
            "outside",
            "meanwhile",
        ] {
            let content = serde_json::json!({"file_path": file, "content": "one\r\ntwo\r\n"});
            native(Arc::new(WriteFileTool::default()), content).await;
        }
        native(
            Arc::new(SearchReplaceTool::new(dirs)),
            serde_json::json!({"glob": "replaced", "search": "two", "replace": "2"}),
        )
        .await;
        std::fs::write(root.join("outside"), "one\r\nsomebody's line\r\n").unwrap();
        program("bash", &[("formatted", "ONE\nTWO\n")]).await;
        // An edit from outside is not taken over by the next command, whatever that does.
        program("bash", &[("outside", "ONE\nsomebody's line\n")]).await;
        program("subagent_codex", &[("delegated", "by codex\n")]).await;
        // Nor is one made while a delegate that cannot write is running.
        program("subagent_reader", &[("meanwhile", "somebody's\n")]).await;
        std::fs::remove_file(root.join("removed")).unwrap();

        git(&root, &["add", "-A"]);
        let mut commit = exec("bash", serde_json::json!({"command": "git commit -m all"}));
        let result = ctx
            .waterfall::<ToolsExecute, _>(&mut commit, |_| {
                Box::pin(async { ToolResult::default() })
            })
            .await;
        assert!(!result.is_error, "{}", result.content);
        let seen = policy.seen.lock().unwrap();
        assert!(
            seen[0].contains("last write in 2 file(s): \"meanwhile\", \"outside\""),
            "{seen:?}"
        );
    }

    #[tokio::test]
    async fn fresh_index_review_cannot_inherit_a_blanket_or_earlier_authorization() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("user.txt"), "original").unwrap();
        git(root.path(), &["add", "--", "user.txt"]);
        for auth in [
            Authorization::No,
            Authorization::Presumed,
            Authorization::ByPerson,
        ] {
            let policy = Arc::new(Policy {
                seen: Mutex::new(vec![]),
                change: None,
                deny: true,
            });
            let result = run(root.path(), "git commit -m fix", auth, Some(policy.clone())).await;
            assert!(result.is_error);
            assert_eq!(result.content, "Refused: user denied");
            assert!(policy.seen.lock().unwrap()[0].contains("user.txt"));
        }
        let policy = Arc::new(Policy {
            seen: Mutex::new(vec![]),
            change: Some(root.path().into()),
            deny: false,
        });
        let result = run(
            root.path(),
            "git commit -m fix",
            Authorization::No,
            Some(policy),
        )
        .await;
        assert!(result.is_error && result.content.contains("changed during review"));
        let result = run(root.path(), "git commit -m fix", Authorization::No, None).await;
        assert!(result.is_error && result.content.contains("approval policy"));
    }
    #[tokio::test]
    async fn explicit_stage_passes_and_an_unchanged_review_may_execute() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("user.txt"), "original").unwrap();
        let policy = Arc::new(Policy {
            seen: Mutex::new(vec![]),
            change: None,
            deny: false,
        });
        let result = run(
            root.path(),
            "git add -- user.txt",
            Authorization::No,
            Some(policy.clone()),
        )
        .await;
        assert_eq!(result.content, "executed");
        assert!(policy.seen.lock().unwrap().is_empty());
        let result = run(
            root.path(),
            "git add -A",
            Authorization::No,
            Some(policy.clone()),
        )
        .await;
        assert_eq!(result.content, "executed");
        assert!(policy.seen.lock().unwrap()[0].contains("user.txt"));
        git(root.path(), &["add", "--", "user.txt"]);
        let result = run(
            root.path(),
            "git commit -m fix",
            Authorization::No,
            Some(policy),
        )
        .await;
        assert_eq!(result.content, "executed");
    }
    #[tokio::test]
    async fn review_guidance_excludes_shell_arguments_and_comments() {
        let root = tempfile::tempdir().unwrap();
        for command in [
            r#"git add --patch "a;b""#,
            r"git add --patch a\;b",
            "git add --patch a;",
            "git add --patch a 2>&1 | tail -5",
            "git add --patch a # FAKE_SECRET",
            "git add --patch 'FAKE_SECRET\n&& git commit'",
        ] {
            let result = run(root.path(), command, Authorization::No, None).await;
            assert!(result.is_error, "{command}");
            assert!(
                result
                    .content
                    .contains("bash: Git index review cannot preview these git add options"),
                "{}",
                result.content
            );
            assert!(!result.content.contains("separate standalone invocation"));
            assert!(!result.content.contains("FAKE_SECRET"));
        }
        let long = format!("git add --patch FAKE_SECRET{}", "x".repeat(4096));
        let result = run(root.path(), &long, Authorization::No, None).await;
        assert!(result.is_error && result.content.len() < 350);
        assert!(!result.content.contains("FAKE_SECRET"));
    }

    #[tokio::test]
    async fn compound_instructions_follow_the_review_and_do_not_repeat_arguments() {
        use atomcode_capabilities::world::ShellDialect;
        let root = tempfile::tempdir().unwrap();
        for (tool, command) in [
            ("bash", "git add a && git commit -m FAKE_SECRET"),
            ("bash_start", "cd FAKE_SECRET && git commit -m fix"),
            ("bash", "git add a\ngit commit -m FAKE_SECRET"),
            ("pwsh", "& git add a && git commit -m FAKE_SECRET"),
        ] {
            let result = run_in(
                root.path(),
                command,
                Authorization::No,
                None,
                ShellDialect::Bash,
                tool,
            )
            .await;
            assert!(result.is_error);
            assert!(result.content.contains(&format!("{tool}: ")));
            assert!(
                result.content.contains("separate standalone invocation"),
                "{}",
                result.content
            );
            assert!(!result.content.contains("FAKE_SECRET"));
        }
        let dynamic = run(
            root.path(),
            r#"git add "$FAKE_SECRET""#,
            Authorization::No,
            None,
        )
        .await;
        assert!(dynamic.is_error);
        assert!(dynamic.content.contains("without dynamic expansion"));
        assert!(!dynamic.content.contains("FAKE_SECRET"));
    }

    #[tokio::test]
    async fn approval_and_index_changes_do_not_suggest_rewriting_the_command() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        std::fs::write(root.path().join("user.txt"), "original").unwrap();
        let no_policy = run(root.path(), "git add -A", Authorization::No, None).await;
        assert!(no_policy.is_error);
        assert_eq!(
            no_policy.content,
            "Refused: Git index review requires an approval policy."
        );
        git(root.path(), &["add", "--", "user.txt"]);
        let change_policy = Arc::new(Policy {
            seen: Mutex::new(vec![]),
            change: Some(root.path().into()),
            deny: false,
        });
        let drifted = run(
            root.path(),
            "git commit -m fix",
            Authorization::No,
            Some(change_policy),
        )
        .await;
        assert!(drifted.is_error);
        assert!(drifted.content.contains("changed during review"));
        assert!(!drifted.content.contains("git commit -m fix"));
    }
}
