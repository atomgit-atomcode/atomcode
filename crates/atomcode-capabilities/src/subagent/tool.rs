//! `ExternalSubagentTool` — exposes one named external-agent instance as a
//! kernel tool the main model can call (`subagent_<name>`), plus the factory
//! that builds a backend from a profile and the registration helper that probes
//! the binary and mounts a tool per enabled profile.
//!
//! Phase 1 / T1.5 of the external-agent subagent-driver spec.

use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use atomcode_kernel::tool::{RiskLevel, Tool, ToolContext, ToolRegistry, ToolResult};

use super::claude_code::ClaudeCodeBackend;
use super::codex::CodexBackend;
use super::read_only_cli::ReadOnlyCliBackend;
use super::{
    ExternalSubagentProfile, PermissionMode, RunOptions, SubagentBackend, SubagentError,
    SubagentEvent, SubagentKind, SubagentRun, SubagentStopReason,
};

/// Derive the tool name for a profile: `subagent_<sanitized name>`. Any char
/// that is not ASCII-alphanumeric becomes `_` so the name is a valid tool id.
pub fn tool_name_for(profile_name: &str) -> String {
    let sanitized: String = profile_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("subagent_{sanitized}")
}

/// Build a backend from a resolved profile.
pub fn build_backend(profile: &ExternalSubagentProfile) -> Box<dyn SubagentBackend> {
    let timeout = profile.timeout;
    match profile.kind {
        SubagentKind::Grok | SubagentKind::OpenCode => {
            Box::new(ReadOnlyCliBackend(profile.clone()))
        }
        SubagentKind::Codex => {
            let mut b = CodexBackend::new(&profile.name, profile.permission)
                .allow_dangerous(profile.allow_dangerous);
            if let Some(m) = &profile.model {
                b = b.with_model(m.clone());
            }
            if let Some(t) = timeout {
                b = b.with_timeout(t);
            }
            Box::new(b)
        }
        SubagentKind::ClaudeCode => {
            let mut b = ClaudeCodeBackend::new(&profile.name, profile.permission)
                .allow_dangerous(profile.allow_dangerous);
            if let Some(m) = &profile.model {
                b = b.with_model(m.clone());
            }
            if let Some(t) = timeout {
                b = b.with_timeout(t);
            }
            Box::new(b)
        }
    }
}

/// Whether an EXECUTABLE named `bin` is found on `PATH`. Bare probe (no spawn), by the
/// same lookup that starts it, so a tool is never mounted for a program that cannot run.
pub fn binary_on_path(bin: &str) -> bool {
    crate::process_utils::find_on_path(bin).is_some()
}

/// Serialize writable external CLIs across sessions/processes sharing a
/// product directory. A linked worktree has its own .git file. Keep the
/// lock file in place so competing opens always refer to the same inode.
fn workspace_writer(cwd: &Path, lock_dir: &Path) -> Result<std::fs::File, String> {
    use sha2::{Digest, Sha256};
    let fail = |e| format!("cannot lock external agent workspace: {e}");
    let cwd = crate::pathnorm::canonicalize(cwd).map_err(fail)?;
    let mut root = cwd.as_path();
    for dir in cwd.ancestors() {
        if dir.join(".git").try_exists().map_err(fail)? {
            root = dir;
            break;
        }
    }
    std::fs::create_dir_all(lock_dir).map_err(fail)?;
    let key = Sha256::digest(crate::pathnorm::path_case_key(root).as_bytes());
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_dir.join(format!("{key:x}.lock")))
        .map_err(fail)?;
    file.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => "another writable external agent is active in this workspace. Wait for it to finish or use a separate Git worktree.".to_owned(),
        std::fs::TryLockError::Error(e) => fail(e),
    })?;
    Ok(file)
}

/// A named external-agent instance mounted as a kernel tool.
pub struct ExternalSubagentTool {
    tool_name: String,
    description: String,
    backend: Box<dyn SubagentBackend>,
    /// Whether the instance is read-only (drives `read_only_hint` / `risk`).
    read_only: bool,
    lock_dir: PathBuf,
    default_effort: Option<String>,
    timeout_ceiling: std::time::Duration,
}

impl ExternalSubagentTool {
    /// Build a tool from a profile-built backend.
    pub fn new(
        backend: Box<dyn SubagentBackend>,
        permission: PermissionMode,
        lock_dir: &Path,
    ) -> Self {
        let name = backend.name().to_string();
        let tool_name = tool_name_for(&name);
        let agent = match backend.kind() {
            SubagentKind::Codex => "Codex",
            SubagentKind::ClaudeCode => "Claude Code",
            SubagentKind::Grok => "Grok Build",
            SubagentKind::OpenCode => "OpenCode",
        };
        let description = format!(
            "Delegate a self-contained coding task to the {agent} agent \
             (instance `{name}`, {perm} mode). Provide ONE detailed, standalone \
             prompt in `prompt`: the agent runs in a separate process with no \
             access to this conversation, so include all needed context. List essential \
             workspace-relative files in `required_files` for a launch-time read check. \
             Returns the agent's final answer.{limits}",
            perm = permission,
            limits = read_only_limits(backend.kind(), permission),
        );
        Self {
            lock_dir: lock_dir.to_owned(),
            default_effort: None,
            timeout_ceiling: super::DEFAULT_AGENT_TIMEOUT,
            tool_name,
            description,
            backend,
            read_only: permission == PermissionMode::ReadOnly,
        }
    }
}

/// What a read-only agent cannot find out for itself, so that the prompt says it.
/// Codex runs its commands in a sandbox and needs none of this.
fn read_only_limits(kind: SubagentKind, permission: PermissionMode) -> &'static str {
    match kind {
        _ if permission != PermissionMode::ReadOnly => "",
        SubagentKind::Codex => "",
        SubagentKind::ClaudeCode => {
            " It can only read and search files. It runs no commands and does not see the \
             project's instruction files: put a diff or any project rule it needs in the prompt."
        }
        SubagentKind::Grok | SubagentKind::OpenCode => {
            " It can only read and search files: put a diff or other command output it needs \
             in the prompt."
        }
    }
}

/// Accept the standard object or a bare non-JSON prompt.
fn parse_request(args: &str) -> Result<(String, Vec<PathBuf>, RunOptions), &'static str> {
    const MISSING_PROMPT: &str = "missing required `prompt` (a self-contained task string).";
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return Err(MISSING_PROMPT);
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        // A truncated request must not silently discard its workspace checks
        // or deadline and launch the serialized arguments as a bare task.
        if trimmed.starts_with('{') {
            return Err("malformed JSON task object; supply a complete object with `prompt`");
        }
        return Ok((trimmed.to_owned(), Vec::new(), RunOptions::default()));
    };
    let prompt = value["prompt"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(MISSING_PROMPT)?;
    let files = value
        .get("required_files")
        .map(required_files)
        .transpose()?;
    let prompt = prompt.to_owned();
    let options = serde_json::from_value(value)
        .map_err(|_| "invalid model, reasoning_effort or timeout_secs")?;
    Ok((prompt, files.unwrap_or_default(), options))
}

fn err(content: impl Into<String>) -> ToolResult {
    ToolResult {
        call_id: String::new(),
        content: content.into(),
        is_error: true,
        images: Vec::new(),
    }
}

fn required_files(files: &serde_json::Value) -> Result<Vec<PathBuf>, &'static str> {
    files
        .as_array()
        .filter(|files| files.len() <= 16)
        .ok_or("`required_files` must be an array of at most 16 workspace-relative file paths")?
        .iter()
        .map(|file| {
            let path = Path::new(file.as_str().unwrap_or_default());
            if path.components().any(|part| matches!(part, Component::Normal(_)))
                && path.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
            {
                Ok(path.to_owned())
            } else {
                Err("`required_files` paths must be relative to the workspace without parent traversal")
            }
        })
        .collect()
}

/// Checks the launcher's ambient access. A backend can apply further sandbox
/// restrictions after startup, so passing this check is not a permission grant.
async fn check_workspace(cwd: &Path, files: &[PathBuf]) -> Result<(), SubagentError> {
    use tokio::io::AsyncReadExt;

    let unavailable = |path: &Path, e: std::io::Error| {
        let diagnostic = format!("cannot read {}: {e}", path.display());
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            SubagentError::PermissionDenied(diagnostic)
        } else {
            SubagentError::WorkspaceUnavailable(diagnostic)
        }
    };
    let mut entries = tokio::fs::read_dir(cwd)
        .await
        .map_err(|e| unavailable(cwd, e))?;
    entries
        .next_entry()
        .await
        .map_err(|e| unavailable(cwd, e))?;
    if files.is_empty() {
        return Ok(());
    }
    let root = tokio::fs::canonicalize(cwd)
        .await
        .map_err(|e| unavailable(cwd, e))?;
    for file in files {
        let path = root.join(file);
        let canonical = tokio::fs::canonicalize(&path)
            .await
            .map_err(|e| unavailable(&path, e))?;
        if !canonical.starts_with(&root) {
            return Err(SubagentError::WorkspaceUnavailable(format!(
                "required file {} resolves outside the workspace",
                file.display()
            )));
        }
        let metadata = tokio::fs::metadata(&canonical)
            .await
            .map_err(|e| unavailable(&path, e))?;
        if !metadata.is_file() {
            return Err(SubagentError::WorkspaceUnavailable(format!(
                "required file {} is not a regular file",
                file.display()
            )));
        }
        let mut handle = tokio::fs::File::open(&canonical)
            .await
            .map_err(|e| unavailable(&path, e))?;
        handle
            .read(&mut [0])
            .await
            .map_err(|e| unavailable(&path, e))?;
    }
    Ok(())
}

#[async_trait]
impl Tool for ExternalSubagentTool {
    fn name(&self) -> &str {
        &self.tool_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> serde_json::Value {
        let mut schema = serde_json::json!({
            "type": "object",
            "properties": {
                "prompt": {
                    "type": "string",
                    "description": "The full, self-contained task for the external agent."
                },
                "required_files": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": 16,
                    "description": "Optional existing files relative to the workspace that must be readable before launch."
                }
            },
            "required": ["prompt"]
        });
        let efforts = self.backend.kind().efforts();
        if !efforts.is_empty() {
            let fields = &mut schema["properties"];
            fields["model"] = serde_json::json!({"type":"string","description":"External CLI model ID. Only override the profile when requested."});
            fields["reasoning_effort"] = serde_json::json!({"type":"string","enum":efforts,"description":"Use a level supported by the selected external model."});
            fields["timeout_secs"] = serde_json::json!({"type":"integer","minimum":1,"maximum":self.timeout_ceiling.as_secs(),"description":"Optional shorter deadline in seconds. Omit for the full profile budget."});
        }
        schema
    }

    fn read_only_hint(&self) -> bool {
        self.read_only
    }

    fn risk(&self, _args: &str) -> RiskLevel {
        // A read-only instance cannot modify anything; any writing instance runs
        // an external agent that may edit files → gate it via approval.
        if self.read_only {
            RiskLevel::Safe
        } else {
            RiskLevel::Risky
        }
    }

    /// One "Always" grant covers the whole instance (every call to this tool),
    /// not per-prompt — approving the codex-primary subagent once is intentional.
    fn always_grant_scope(&self, _args: &str) -> String {
        self.tool_name.clone()
    }

    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let (prompt, files, mut options) = match parse_request(args) {
            Ok(request) => request,
            Err(e) => return err(format!("{}: {e}", self.tool_name)),
        };
        options.reasoning_effort = options
            .reasoning_effort
            .or_else(|| self.default_effort.clone());
        if let Err(e) = options.validate(self.backend.kind()) {
            return err(format!("{}: {e}", self.tool_name));
        }
        if let Err(e) = options.timeout(self.timeout_ceiling) {
            return err(format!("{}: {e}", self.tool_name));
        }
        tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => {
                return err(format!("{}: cancelled before completion.", self.tool_name));
            }
            check = check_workspace(&ctx.working_dir, &files) => {
                if let Err(e) = check {
                    return err(format!("{}: launch preflight: {e}", self.tool_name));
                }
            }
        }

        let _writer = if self.read_only {
            None
        } else {
            match workspace_writer(&ctx.working_dir, &self.lock_dir) {
                Ok(file) => Some(file),
                Err(reason) => return err(format!("{}: {reason}", self.tool_name)),
            }
        };
        // Forward the agent's activity stream to the driver progress channel.
        let progress = ctx.progress.clone();
        let mut run = SubagentRun::new(prompt, ctx.working_dir.clone());
        run.options = options;
        run.cancel = ctx.cancel.clone();
        run.on_event = Some(Box::new(move |ev| {
            if let SubagentEvent::Activity(line) = ev {
                progress.emit(line);
            }
        }));

        match self.backend.run(run).await {
            Ok(res) => match res.stop_reason {
                SubagentStopReason::Completed if res.output.trim().is_empty() => err(format!(
                    "{}: external agent exited without a final answer.",
                    self.tool_name
                )),
                SubagentStopReason::Completed => ToolResult {
                    call_id: String::new(),
                    content: res.output,
                    is_error: false,
                    images: Vec::new(),
                },
                SubagentStopReason::Cancelled => {
                    err(format!("{}: cancelled before completion.", self.tool_name))
                }
                SubagentStopReason::Timeout => err(format!(
                    "{}: timed out.{}",
                    self.tool_name,
                    if res.output.is_empty() {
                        String::new()
                    } else {
                        format!(" Partial output:\n{}", res.output)
                    }
                )),
                SubagentStopReason::PermissionDenied => err(format!(
                    "{}: the agent could not proceed (permission denied).",
                    self.tool_name
                )),
            },
            Err(SubagentError::DangerousModeRefused) => err(format!(
                "{}: bypass permission mode is not allowed in this context.",
                self.tool_name
            )),
            Err(e @ SubagentError::PermissionDenied(_)) => err(format!(
                "{}: {e}. Verify access using this agent's execution environment before retrying.",
                self.tool_name
            )),
            Err(e @ SubagentError::RateLimited { .. }) => {
                // A limit on one model leaves the others usable.
                let family = match &e {
                    SubagentError::RateLimited { message, .. } => {
                        super::failure::claude_limited_family(message)
                    }
                    _ => None,
                };
                let next = match family {
                    Some(family) => format!(
                        "Only {family} is used up: pass another `model`, or wait for the quota to reset."
                    ),
                    None => "Wait for the provider quota to reset before retrying.".to_owned(),
                };
                err(format!("{}: {e}. {next}", self.tool_name))
            }
            Err(e) => err(format!("{}: {e}", self.tool_name)),
        }
    }
}

/// Register one tool per enabled profile whose backing binary is present on
/// `PATH`. Profiles whose binary is missing are skipped rather than failing
/// assembly; their absence is logged without a startup notice. Returns the
/// registered tool names and actionable configuration warnings for the host
/// to display (not stderr, which a full-screen front end may be holding).
pub fn register_external_subagent_tools(
    registry: &mut ToolRegistry,
    profiles: &[ExternalSubagentProfile],
    lock_dir: &Path,
) -> (Vec<String>, Vec<String>) {
    register_external_subagent_tools_with(registry, profiles, lock_dir, binary_on_path)
}

fn register_external_subagent_tools_with(
    registry: &mut ToolRegistry,
    profiles: &[ExternalSubagentProfile],
    lock_dir: &Path,
    binary_available: impl Fn(&str) -> bool,
) -> (Vec<String>, Vec<String>) {
    let mut registered = Vec::new();
    let mut skipped = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for profile in profiles {
        if matches!(profile.kind, SubagentKind::Grok | SubagentKind::OpenCode)
            && profile.permission != PermissionMode::ReadOnly
        {
            skipped.push(format!(
                "subagent: `{}` ({}) currently supports only read-only delegation; skipped",
                profile.name, profile.kind
            ));
            continue;
        }
        if !binary_available(profile.kind.binary()) {
            tracing::info!(
                profile = %profile.name,
                kind = %profile.kind,
                binary = profile.kind.binary(),
                "optional external subagent skipped: binary not found on PATH"
            );
            continue;
        }
        let backend = build_backend(profile);
        let mut tool = ExternalSubagentTool::new(backend, profile.permission, lock_dir);
        tool.default_effort = profile.reasoning_effort.clone();
        tool.timeout_ceiling = profile.timeout.unwrap_or(super::DEFAULT_AGENT_TIMEOUT);
        let tool_name = tool.name().to_string();
        // Two profiles whose names sanitize to the same tool id would silently
        // overwrite in the registry (BTreeMap::insert) — the later one winning
        // with a possibly different permission posture. Refuse the collision.
        if !seen.insert(tool_name.clone()) {
            skipped.push(format!(
                "subagent: `{}` → tool `{tool_name}` collides with an earlier profile; skipped \
                 (rename to a distinct instance name)",
                profile.name
            ));
            continue;
        }
        registered.push(tool_name);
        registry.register(std::sync::Arc::new(tool));
    }
    (registered, skipped)
}

#[cfg(test)]
mod tests {
    use super::super::SubagentResult;
    use super::*;
    use tokio_util::sync::CancellationToken;

    struct StubBackend {
        name: String,
        kind: SubagentKind,
        result: SubagentResult,
    }

    #[async_trait]
    impl SubagentBackend for StubBackend {
        fn name(&self) -> &str {
            &self.name
        }
        fn kind(&self) -> SubagentKind {
            self.kind
        }
        fn capabilities(&self) -> super::super::SubagentCapabilities {
            Default::default()
        }
        async fn run(&self, req: SubagentRun) -> Result<SubagentResult, SubagentError> {
            // Echo prompt into an activity event to prove wiring, then return canned.
            req.emit(SubagentEvent::Activity(format!("got: {}", req.prompt)));
            Ok(self.result.clone())
        }
    }

    fn stub_tool(output: &str) -> ExternalSubagentTool {
        let backend = StubBackend {
            name: "codex-primary".into(),
            kind: SubagentKind::Codex,
            result: SubagentResult {
                output: output.into(),
                stop_reason: SubagentStopReason::Completed,
            },
        };
        ExternalSubagentTool::new(
            Box::new(backend),
            PermissionMode::ReadOnly,
            Path::new("unused"),
        )
    }

    fn ctx() -> ToolContext {
        ToolContext {
            working_dir: std::env::temp_dir(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    #[tokio::test]
    async fn writer_lock_covers_subdirectories_but_allows_readers_and_other_worktrees() {
        let tmp = tempfile::tempdir().unwrap();
        let locks = tmp.path().join("locks");
        let root = tmp.path().join("project");
        let child = root.join("src");
        let linked = root.join("other");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir(&child).unwrap();
        std::fs::create_dir(&linked).unwrap();
        std::fs::write(linked.join(".git"), "gitdir: elsewhere").unwrap();
        let lease = workspace_writer(&root, &locks).unwrap();
        let mut context = ctx();
        context.working_dir = child;
        let mut tool = stub_tool("OK");
        tool.lock_dir = locks.clone();
        assert!(!tool.execute("read", &context).await.is_error);
        tool.read_only = false;
        let conflict = tool.execute("write", &context).await;
        assert!(conflict.is_error && conflict.content.contains("separate Git worktree"));
        assert!(workspace_writer(&linked, &locks).is_ok());
        drop(lease);
        assert!(!tool.execute("write", &context).await.is_error);
        assert!(workspace_writer(&root, &locks).is_ok());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn validates_per_task_options_before_launch_and_rejects_empty_answers() {
        let mut tool = stub_tool("OK");
        tool.timeout_ceiling = std::time::Duration::from_secs(90);
        let fields = &tool.parameters_schema()["properties"];
        assert_eq!(fields["timeout_secs"]["maximum"], 90);
        let levels = fields["reasoning_effort"]["enum"].as_array().unwrap();
        for effort in ["max", "ultra"] {
            assert!(levels.iter().any(|v| v == effort));
        }
        for args in [
            r#"{"prompt":"x","required_files":["missing"],"timeout_secs":1"#,
            r#"{"prompt":"x","timeout_secs":91}"#,
            r#"{"prompt":"x","timeout_secs":0}"#,
            r#"{"prompt":"x","timeout_secs":"1"}"#,
            r#"{"prompt":"x","model":"--help"}"#,
            r#"{"prompt":"x","reasoning_effort":"invalid"}"#,
        ] {
            assert!(tool.execute(args, &ctx()).await.is_error, "{args}");
        }
        let args =
            r#"{"prompt":"x","model":"special","reasoning_effort":"ultra","timeout_secs":90}"#;
        assert_eq!(tool.execute(args, &ctx()).await.content, "OK");
        assert!(stub_tool("  ").execute("task", &ctx()).await.is_error);
        let (_, _, options) = parse_request(args).unwrap();
        assert!(options.validate(SubagentKind::OpenCode).is_err());
        assert!(options.validate(SubagentKind::ClaudeCode).is_err());
    }

    #[tokio::test]
    async fn long_final_answer_survives_artifact_spill_without_progress() {
        use crate::tools::output_artifact::{ArtifactMiddleware, ArtifactStore};
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(ArtifactStore::new(dir.path()));
        let answer = format!("{}中间结论{}", "a".repeat(45000), "b".repeat(45000));
        let mut result = stub_tool(&answer).execute("progress only", &ctx()).await;
        assert_eq!(result.content, answer);
        ArtifactMiddleware::new(store.clone())
            .spill(&mut result, false)
            .await;
        let id = result
            .content
            .split_once("artifact_id=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        let bytes = store.get(id, 0, answer.len()).unwrap().unwrap();
        assert_eq!(bytes, answer.as_bytes());
    }

    #[test]
    fn tool_name_sanitizes() {
        assert_eq!(tool_name_for("codex-primary"), "subagent_codex_primary");
        assert_eq!(tool_name_for("claude review 2"), "subagent_claude_review_2");
        assert_eq!(tool_name_for("x/../y"), "subagent_x____y");
    }

    #[test]
    fn tool_name_and_schema() {
        let tool = stub_tool("ok");
        assert_eq!(tool.name(), "subagent_codex_primary");
        assert!(tool.description().contains("Codex"));
        assert!(tool.description().contains("codex-primary"));
        let schema = tool.parameters_schema();
        assert_eq!(schema["required"][0], "prompt");
    }

    #[test]
    fn read_only_instance_is_safe_writing_is_risky() {
        let ro = stub_tool("x");
        assert!(ro.read_only_hint());
        assert!(matches!(ro.risk(""), RiskLevel::Safe));

        let backend = StubBackend {
            name: "codex-w".into(),
            kind: SubagentKind::Codex,
            result: SubagentResult {
                output: "x".into(),
                stop_reason: SubagentStopReason::Completed,
            },
        };
        let rw = ExternalSubagentTool::new(
            Box::new(backend),
            PermissionMode::AcceptEdits,
            Path::new("unused"),
        );
        assert!(!rw.read_only_hint());
        assert!(matches!(rw.risk(""), RiskLevel::Risky));
    }

    /// The caller has to put in the prompt what the delegate cannot look up.
    #[test]
    fn a_read_only_delegate_says_what_it_cannot_see() {
        let describe = |kind, permission| {
            let profile = ExternalSubagentProfile {
                permission,
                ..ExternalSubagentProfile::new("x", kind)
            };
            ExternalSubagentTool::new(build_backend(&profile), permission, Path::new("unused"))
                .description()
                .to_owned()
        };
        let read_only = PermissionMode::ReadOnly;
        let claude = describe(SubagentKind::ClaudeCode, read_only);
        assert!(claude.contains("project's instruction files"), "{claude}");
        for kind in [SubagentKind::Grok, SubagentKind::OpenCode] {
            assert!(describe(kind, read_only).contains("command output"));
        }
        for (kind, permission) in [
            (SubagentKind::Codex, read_only),
            (SubagentKind::ClaudeCode, PermissionMode::AcceptEdits),
        ] {
            assert!(!describe(kind, permission).contains("only read"));
        }
    }

    /// A limit on one model has a way round it that a limit on the account has not.
    #[tokio::test]
    async fn a_used_up_model_is_answered_with_another_model() {
        struct Limited(&'static str);
        #[async_trait]
        impl SubagentBackend for Limited {
            fn name(&self) -> &str {
                "claude"
            }
            fn kind(&self) -> SubagentKind {
                SubagentKind::ClaudeCode
            }
            fn capabilities(&self) -> super::super::SubagentCapabilities {
                super::super::SubagentCapabilities::default()
            }
            async fn run(&self, _: SubagentRun) -> Result<SubagentResult, SubagentError> {
                Err(SubagentError::RateLimited {
                    message: format!("You've hit your {} limit", self.0),
                    retry_at: None,
                })
            }
        }
        for (limit, another_model) in [("Opus", true), ("weekly", false)] {
            let tool = ExternalSubagentTool::new(
                Box::new(Limited(limit)),
                PermissionMode::ReadOnly,
                Path::new("unused"),
            );
            let said = tool.execute(r#"{"prompt":"x"}"#, &ctx()).await;
            assert!(said.is_error);
            assert_eq!(
                said.content.contains("another `model`"),
                another_model,
                "{}",
                said.content
            );
        }
    }

    #[test]
    fn parse_request_accepts_object_and_bare_string() {
        assert_eq!(
            parse_request(r#"{"prompt":"do it"}"#).unwrap(),
            ("do it".into(), Vec::new(), RunOptions::default())
        );
        assert_eq!(parse_request("bare prompt").unwrap().0, "bare prompt");
        assert!(parse_request(r#"{"prompt":"  "}"#).is_err());
        assert!(parse_request("").is_err());
        assert!(parse_request(r#"{"other":1}"#).is_err());
        assert!(parse_request(r#"{"prompt":"review","required_files":["../handoff"]}"#).is_err());
    }

    #[tokio::test]
    async fn execute_returns_backend_output() {
        let tool = stub_tool("STUB RESULT");
        let res = tool.execute(r#"{"prompt":"summarize"}"#, &ctx()).await;
        assert!(!res.is_error);
        assert_eq!(res.content, "STUB RESULT");
    }

    #[tokio::test]
    async fn execute_missing_prompt_is_error() {
        let tool = stub_tool("x");
        let res = tool.execute("{}", &ctx()).await;
        assert!(res.is_error);
        assert!(res.content.contains("missing required `prompt`"));
    }

    #[tokio::test]
    async fn execute_checks_required_workspace_files_before_delegating() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = ctx();
        ctx.working_dir = dir.path().to_path_buf();
        let tool = stub_tool("backend ran");
        let args = r#"{"prompt":"review","required_files":["handoff.md"]}"#;
        let missing = tool.execute(args, &ctx).await;
        assert!(missing.is_error);
        assert!(missing
            .content
            .contains("launch preflight: workspace unavailable"));
        assert!(missing.content.contains("handoff.md"));

        std::fs::write(dir.path().join("handoff.md"), "review instructions").unwrap();
        let available = tool.execute(args, &ctx).await;
        assert!(!available.is_error);
        assert_eq!(available.content, "backend ran");
    }

    #[test]
    fn build_backend_maps_kind() {
        let p = ExternalSubagentProfile::new("c", SubagentKind::Codex);
        assert_eq!(build_backend(&p).kind(), SubagentKind::Codex);
        let p = ExternalSubagentProfile::new("cc", SubagentKind::ClaudeCode);
        assert_eq!(build_backend(&p).kind(), SubagentKind::ClaudeCode);
    }

    #[test]
    fn new_read_only_agents_mount_and_write_profiles_are_skipped() {
        let mut registry = ToolRegistry::new();
        let mut writer = ExternalSubagentProfile::new("writer", SubagentKind::OpenCode);
        writer.permission = PermissionMode::AcceptEdits;
        let profiles = [
            ExternalSubagentProfile::new("grok", SubagentKind::Grok),
            ExternalSubagentProfile::new("opencode", SubagentKind::OpenCode),
            writer,
        ];
        let (registered, warnings) = register_external_subagent_tools_with(
            &mut registry,
            &profiles,
            Path::new("unused"),
            |_| true,
        );
        assert_eq!(registered, ["subagent_grok", "subagent_opencode"]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("only read-only"));
        let tools = registry.mount(&["subagent_grok", "subagent_opencode", "subagent_writer"]);
        assert!(tools.get("subagent_grok").is_some());
        assert!(tools.get("subagent_opencode").is_some());
        assert!(tools.get("subagent_writer").is_none());
    }

    #[test]
    fn missing_optional_binaries_do_not_produce_startup_warnings() {
        let mut registry = ToolRegistry::new();
        let profiles = [
            ExternalSubagentProfile::new("codex", SubagentKind::Codex),
            ExternalSubagentProfile::new("claude-code", SubagentKind::ClaudeCode),
        ];
        let (registered, warnings) = register_external_subagent_tools_with(
            &mut registry,
            &profiles,
            Path::new("unused"),
            |_| false,
        );
        assert!(registered.is_empty());
        assert!(registry
            .mount(&["subagent_codex"])
            .get("subagent_codex")
            .is_none());
        assert!(registry
            .mount(&["subagent_claude_code"])
            .get("subagent_claude_code")
            .is_none());
        assert!(warnings.is_empty());
    }

    #[test]
    fn available_optional_agents_still_register_and_collisions_still_warn() {
        let mut registry = ToolRegistry::new();
        let profiles = [
            ExternalSubagentProfile::new("claude-code", SubagentKind::ClaudeCode),
            ExternalSubagentProfile::new("claude_code", SubagentKind::ClaudeCode),
            ExternalSubagentProfile::new("codex", SubagentKind::Codex),
        ];
        let (registered, warnings) = register_external_subagent_tools_with(
            &mut registry,
            &profiles,
            Path::new("unused"),
            |_| true,
        );
        assert_eq!(registered, ["subagent_claude_code", "subagent_codex"]);
        assert!(registry
            .mount(&["subagent_claude_code"])
            .get("subagent_claude_code")
            .is_some());
        assert!(registry
            .mount(&["subagent_codex"])
            .get("subagent_codex")
            .is_some());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("collides"));
    }
}
