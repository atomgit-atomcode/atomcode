//! One shell execution, bound to the submitting shadow and the native bash tool.
use super::*;
use atomcode_capabilities::tools::bash::{batch, BashTool};
use atomcode_harness::agent::Agent;
use atomcode_harness::events::ToolExec;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Spec {
    command: String,
    workdir: PathBuf,
    timeout_ms: u64,
    on_expiry: Expiry,
    stdout_max_bytes: usize,
    #[serde(default)]
    stdin: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    dsh_env: BTreeMap<String, String>,
}
#[derive(Clone, Copy, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Expiry {
    Kill,
    None,
}

fn credential_name(name: &str) -> bool {
    [
        "KEY", "PASSWORD", "SECRET", "TOKEN", "COOKIE", "ASKPASS", "AUTH",
    ]
    .iter()
    .any(|part| name.contains(part))
}

impl Spec {
    fn environment(&self) -> anyhow::Result<Vec<(String, String)>> {
        let mut result: BTreeMap<_, _> = std::env::vars_os()
            .filter_map(|(key, value)| {
                let key = key.into_string().ok()?;
                let name = key.to_ascii_uppercase();
                // Keep the host execution environment small. Credentials may have
                // arbitrary names, so filtering known secret suffixes is insufficient.
                if !matches!(
                    name.as_str(),
                    "PATH"
                        | "HOME"
                        | "TMPDIR"
                        | "TEMP"
                        | "TMP"
                        | "LANG"
                        | "LC_ALL"
                        | "LC_CTYPE"
                        | "TZ"
                        | "SYSTEMROOT"
                        | "WINDIR"
                        | "USERPROFILE"
                        | "PATHEXT"
                ) {
                    return None;
                }
                Some((key, value.into_string().ok()?))
            })
            .collect();
        for (name, value) in [
            ("GIT_TERMINAL_PROMPT", "0"),
            ("NO_COLOR", "1"),
            ("TERM", "dumb"),
            ("PAGER", "cat"),
            ("GIT_PAGER", "cat"),
        ] {
            result.insert(name.into(), value.into());
        }
        for (managed, entries) in [(false, &self.env), (true, &self.dsh_env)] {
            for (key, value) in entries {
                let name = key.to_ascii_uppercase();
                anyhow::ensure!(
                    !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0'),
                    "Invalid shell environment entry"
                );
                anyhow::ensure!(
                    !credential_name(&name) && !name.starts_with("ATOMCODE_"),
                    "Explicit credential environment cannot be submitted for shell review"
                );
                anyhow::ensure!(
                    !managed || name.starts_with("DSH_"),
                    "Invalid DSH environment name"
                );
                // Windows environment names are case-insensitive.
                #[cfg(windows)]
                result.retain(|k, _| !key.eq_ignore_ascii_case(k));
                result.insert(key.clone(), value.clone());
            }
        }
        Ok(result.into_iter().collect())
    }
}

pub(super) async fn run(
    agent: &Agent,
    cwd: &Path,
    params: &Value,
    operations: &filesystem::Operations,
    spills: Arc<batch::SpillFiles>,
    cancel: CancellationToken,
) -> anyhow::Result<Value> {
    let spec: Spec = serde_json::from_value(params["spec"].clone())?;
    let filesystem = agent
        .ctx()
        .service::<atomcode_harness::seams::FsSvc>()
        .ok_or_else(|| anyhow::anyhow!("Native filesystem unavailable"))?;
    let canonical_cwd = filesystem.canonicalize(cwd).await?;
    anyhow::ensure!(
        spec.workdir.is_absolute()
            && filesystem.canonicalize(&spec.workdir).await? == canonical_cwd,
        "DSH shell working-directory override is not supported by the mounted workspace gate"
    );
    anyhow::ensure!(
        !spec.command.is_empty()
            && !spec.command.contains('\0')
            && spec.timeout_ms > 0
            && spec.timeout_ms <= 600_000
            && (1..=16 * 1024 * 1024).contains(&spec.stdout_max_bytes),
        "Invalid shell command or resource limit"
    );
    let environment = spec.environment()?;
    let args = json!({"command":spec.command,"dsh_batch":spec});
    let tool = agent
        .ctx()
        .service::<ToolsSvc>()
        .and_then(|tools| tools.get("bash"))
        .ok_or_else(|| anyhow::anyhow!("Native bash unavailable"))?;
    anyhow::ensure!(
        (tool.as_ref() as &dyn std::any::Any).is::<BashTool>(),
        "Native bash tool required"
    );
    let id = uuid::Uuid::new_v4().to_string();
    let parent = params["parentCall"].as_str();
    let _pending = operations
        .enter(id.clone(), parent)
        .ok_or_else(|| anyhow::anyhow!("Recursive shell request from a tool policy"))?;
    let (turn, round) = filesystem::parent_step(agent, parent);
    let call = atomcode_kernel::tool::ToolCall {
        id: id.clone(),
        name: "bash".into(),
        arguments: args.to_string(),
    };
    let exec = ToolExec {
        call,
        turn,
        round,
        authorization: Default::default(),
        working_dir: cwd.into(),
    };
    let operation = cancel.child_token();
    let _abort = operation.clone().drop_guard();
    let run = atomcode_harness::exec::execute_nested(agent.ctx(),operation,cwd.into(),exec,tool,
        Some("Run this plugin shell command with the displayed directory and input. Approval applies only to this call."));
    let process = Arc::new(OnceLock::new());
    let batch = batch::Batch {
        process: process.clone(),
        command: spec.command,
        cwd: cwd.into(),
        canonical_cwd,
        filesystem,
        environment,
        stdin: spec.stdin.map(String::into_bytes),
        limit: matches!(spec.on_expiry, Expiry::Kill)
            .then(|| Duration::from_millis(spec.timeout_ms)),
        stdout_bytes: spec.stdout_max_bytes,
        stderr_bytes: 64_000,
        can_publish_output: atomcode_harness::exec::can_publish_nested_output,
    };
    let turn_cancel = agent.cancel_token();
    let gated = atomcode_harness::agent::as_agent(
        agent.ctx().clone(),
        batch::through_tool(args, batch, &id, spills, run),
    );
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {}
        _ = turn_cancel.cancelled() => {}
        result = gated => return result.map_err(anyhow::Error::msg),
    }
    // The gated future (including any pending approval or pipe reader) was
    // dropped by select. We retain the exact process that reached the terminal.
    if let Some(child) = process.get() {
        child.cancel_batch().await.map_err(anyhow::Error::msg)?;
    }
    // Result policies have not released a receipt. Only acknowledge quiescence.
    Ok(json!({"cancelled":true,"exitCode":null,"signalNumber":null}))
}
