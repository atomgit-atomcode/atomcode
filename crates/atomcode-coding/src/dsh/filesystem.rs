//! Agent-scoped filesystem requests use the installed native tools and their policy chains.
use super::*;
use atomcode_capabilities::tools::read::byte_request::{filesystem_error_code, ByteRead};
use atomcode_capabilities::tools::{write::guarded, WriteFileTool};
use atomcode_harness::session::SessionEvent;
use tokio_util::sync::CancellationToken;

// A policy processing a nested filesystem operation cannot recursively invoke the same policy
// chain. Track actual child IDs per shadow so parallel sibling operations still work.
#[derive(Default)]
pub(super) struct Operations(Mutex<HashSet<String>>);

pub(super) struct PendingOperation<'a>(&'a Operations, String);
impl Drop for PendingOperation<'_> {
    fn drop(&mut self) {
        self.0 .0.lock().unwrap().remove(&self.1);
    }
}

impl Operations {
    pub(super) fn enter(&self, id: String, parent: Option<&str>) -> Option<PendingOperation<'_>> {
        let mut active = self.0.lock().unwrap();
        if parent.is_some_and(|p| active.contains(p)) {
            return None;
        }
        active.insert(id.clone());
        Some(PendingOperation(self, id))
    }
}

pub(super) fn parent_step(
    agent: &atomcode_harness::agent::Agent,
    parent: Option<&str>,
) -> (u64, u32) {
    let turn = agent.session().current_turn();
    let round = parent
        .and_then(|parent| {
            agent.session().read_after(0, |events| {
                events.iter().rev().find_map(|logged| match &logged.event {
                    SessionEvent::ToolStarted {
                        turn: t,
                        round,
                        call,
                    } if *t == turn && call.id == parent => Some(*round),
                    _ => None,
                })
            })
        })
        .unwrap_or(0);
    (turn, round)
}

pub(super) async fn request(
    agent: &atomcode_harness::agent::Agent,
    cwd: &std::path::Path,
    method: &str,
    params: &Value,
    operations: &Operations,
    cancel: CancellationToken,
) -> anyhow::Result<Value> {
    let fs = agent
        .ctx()
        .service::<atomcode_harness::seams::FsSvc>()
        .ok_or_else(|| anyhow::anyhow!("filesystem unavailable"))?;
    let path = cwd.join(
        params["path"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing filesystem path"))?,
    );
    let turn_cancel = agent.cancel_token();
    let run = async {
        let spec = if method == "fs/read" {
            Some(serde_json::from_value::<ByteRead>(params["read"].clone())?)
        } else {
            None
        };
        let entry = matches!(spec, Some(ByteRead::Lstat));
        let target = if entry {
            fs.canonical_entry(&path).await
        } else {
            fs.canonicalize(&path).await
        };
        let canonical = match target {
            Ok(path) => path,
            Err(error) => {
                return Ok(json!({"error":error.message,"code":filesystem_error_code(error.kind)}))
            }
        };
        let display = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("filesystem path is not UTF-8"))?;
        let key = canonical
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("filesystem target is not UTF-8"))?;
        if method == "fs/resolve" {
            return Ok(json!({"displayPath": display, "targetKey":key}));
        }
        if !entry && params["targetKey"].as_str() != Some(key) {
            return Ok(json!({"error":"filesystem target changed","code":"FS_STALE_VERSION"}));
        }
        let write = matches!(
            method,
            "fs/create" | "fs/replace" | "fs/write" | "fs/delete" | "fs/move"
        );
        let name = if write { "write_file" } else { "read_file" };
        let tool = agent
            .ctx()
            .service::<ToolsSvc>()
            .and_then(|tools| tools.get(name))
            .ok_or_else(|| anyhow::anyhow!("native {name} unavailable"))?;
        let native = tool.as_ref() as &dyn std::any::Any;
        let arguments = if write {
            anyhow::ensure!(
                native
                    .downcast_ref::<WriteFileTool>()
                    .is_some_and(|t| t.uses_world(&fs)),
                "native write_file unavailable for this filesystem"
            );
            if method == "fs/move" {
                return super::move_file::request(
                    agent,
                    cwd,
                    params,
                    operations,
                    cancel.child_token(),
                    fs.clone(),
                    tool,
                    path,
                    canonical,
                )
                .await;
            }
            if method == "fs/delete" {
                json!({"file_path":path,"target_path":canonical,"write_intent":"deleteFile","version":params["version"],"diff_basis_version":params["basisVersion"]})
            } else {
                guarded::arguments(
                    &path,
                    &canonical,
                    params["content"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("missing write content"))?,
                    match method {
                        "fs/replace" => guarded::Intent::Replace(
                            params["version"]
                                .as_str()
                                .ok_or_else(|| anyhow::anyhow!("missing expected version"))?,
                        ),
                        "fs/write" => guarded::Intent::Publish {
                            basis_version: params["basisVersion"].as_str(),
                        },
                        _ => guarded::Intent::Create,
                    },
                )
            }
        } else {
            anyhow::ensure!(
                native
                    .downcast_ref::<atomcode_capabilities::tools::ReadFileTool>()
                    .is_some_and(|t| t.uses_world(&fs)),
                "native read_file unavailable for this filesystem"
            );
            spec.ok_or_else(|| anyhow::anyhow!("missing read operation"))?
                .arguments(&path, &canonical)
        };
        let call_id = uuid::Uuid::new_v4().to_string();
        let Some(_pending) = operations.enter(call_id.clone(), params["parentCall"].as_str())
        else {
            return Ok(
                json!({"error":"Recursive operation from the same filesystem policy","code":"FS_IO_ERROR"}),
            );
        };
        let call = atomcode_kernel::tool::ToolCall {
            id: call_id.clone(),
            name: name.into(),
            arguments: arguments.to_string(),
        };
        let (turn, round) = parent_step(agent, params["parentCall"].as_str());
        let exec = atomcode_harness::events::ToolExec {
            call,
            turn,
            round,
            authorization: Default::default(),
            working_dir: cwd.to_owned(),
        };
        let operation = cancel.child_token();
        let _abort = operation.clone().drop_guard();
        let run = atomcode_harness::exec::execute_nested(
            agent.ctx(),
            operation,
            cwd.to_owned(),
            exec,
            tool,
            (method == "fs/delete")
                .then_some("Delete this file. Approval applies only to this deletion."),
        );
        let result = atomcode_harness::agent::as_agent(agent.ctx().clone(), async {
            if let Some(spec) = spec {
                spec.through_tool(&path, &canonical, &call_id, run)
                    .await
                    .map(|bytes| json!({"base64":bytes}))
            } else {
                guarded::through_tool(
                    arguments,
                    params["before"]
                        .as_str()
                        .filter(|_| matches!(method, "fs/replace" | "fs/write" | "fs/delete"))
                        .map(str::to_owned),
                    &call_id,
                    run,
                )
                .await
            }
        })
        .await;
        Ok(result.unwrap_or_else(|(code, reason)| json!({"error":reason,"code":code})))
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => anyhow::bail!("filesystem request cancelled"),
        _ = turn_cancel.cancelled() => anyhow::bail!("agent cancelled"),
        result = run => result,
    }
}
