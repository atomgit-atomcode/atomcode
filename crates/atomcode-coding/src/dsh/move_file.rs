//! Both names of a move pass through their native tool policies before publication.
use super::*;
use atomcode_capabilities::tools::{read::byte_request::filesystem_error_code, write::guarded};
use atomcode_capabilities::world::{FileSystem, MoveDestination, ReviewedPath};
use atomcode_harness::events::ToolExec;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Move {
    destination_path: PathBuf,
    destination_key: PathBuf,
    source_version: String,
    expected_destination: Option<Destination>,
    content: String,
    source_before: Option<String>,
    before: Option<String>,
    basis_version: Option<String>,
}
#[derive(Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Destination {
    CreateIfAbsent,
    ReplaceIfVersion { version: String },
}

impl Move {
    async fn publish(
        self,
        fs: Arc<dyn FileSystem>,
        source: PathBuf,
        source_key: PathBuf,
        destination: PathBuf,
        stop: CancellationToken,
    ) -> Result<Value, (&'static str, String)> {
        let intent = match &self.expected_destination {
            None => MoveDestination::Overwrite,
            Some(Destination::CreateIfAbsent) => MoveDestination::Create,
            Some(Destination::ReplaceIfVersion { version }) => MoveDestination::Replace(version),
        };
        let receipt = fs
            .move_file(
                ReviewedPath {
                    path: &source,
                    canonical: &source_key,
                },
                &self.source_version,
                ReviewedPath {
                    path: &destination,
                    canonical: &self.destination_key,
                },
                intent,
                self.content.as_bytes(),
                &stop,
            )
            .await
            .map_err(|e| (filesystem_error_code(e.kind), e.message))?;
        let operation = if receipt.previous_destination.is_some() {
            "update"
        } else {
            "create"
        };
        let before = self.before.filter(|_| {
            receipt.previous_destination.is_some()
                && receipt.previous_destination == self.basis_version
        });
        let mut result = json!({
            "sourceBefore": self.source_before,
            "destination": {"operation": operation,"version":receipt.destination.version,"before":before,"after":self.content.replace("\r\n","\n")},
            "sourceDeleted": receipt.source_failure.is_none(),
        });
        if let Some(e) = receipt.source_failure {
            result["sourceFailure"] =
                json!({"code":filesystem_error_code(e.kind),"message":e.message});
        }
        Ok(result)
    }
}

pub(super) async fn request(
    agent: &atomcode_harness::agent::Agent,
    cwd: &Path,
    params: &Value,
    operations: &filesystem::Operations,
    cancel: CancellationToken,
    fs: Arc<dyn FileSystem>,
    tool: Arc<dyn Tool>,
    source: PathBuf,
    source_key: PathBuf,
) -> anyhow::Result<Value> {
    let m: Move = serde_json::from_value(params.clone())?;
    let destination = cwd.join(&m.destination_path);
    let dest_key = match fs.canonicalize(&destination).await {
        Ok(key) => key,
        Err(e) => return Ok(json!({"error":e.message,"code":filesystem_error_code(e.kind)})),
    };
    if dest_key != m.destination_key {
        return Ok(json!({"error":"move destination changed","code":"FS_STALE_VERSION"}));
    }
    if dest_key == source_key {
        return Ok(json!({"error":"source and destination are identical","code":"FS_SAME_TARGET"}));
    }
    let src_id = uuid::Uuid::new_v4().to_string();
    let dst_id = uuid::Uuid::new_v4().to_string();
    let Some(_source) = operations.enter(src_id.clone(), params["parentCall"].as_str()) else {
        return Ok(json!({"error":"recursive move from filesystem policy","code":"FS_IO_ERROR"}));
    };
    let _destination = operations.enter(dst_id.clone(), None);
    let source_args = json!({"write_intent":"moveSource","file_path":source,"target_path":source_key,"destination_path":destination,"destination_key":dest_key,"expected_destination":m.expected_destination,"destination_content":m.content,"version":m.source_version});
    let dest_args = json!({"write_intent":"moveDestination","file_path":destination,"target_path":dest_key,"source_path":source,"source_key":source_key,"source_version":m.source_version,"expected":m.expected_destination,"content":m.content});
    let ctx = agent.ctx().clone();
    let cwd = cwd.to_owned();
    let (turn, round) = filesystem::parent_step(agent, params["parentCall"].as_str());
    let call = |id: &str, args: &Value| ToolExec {
        call: atomcode_kernel::tool::ToolCall {
            id: id.into(),
            name: "write_file".into(),
            arguments: args.to_string(),
        },
        turn,
        round,
        authorization: Default::default(),
        working_dir: cwd.clone(),
    };
    let dst_exec = call(&dst_id, &dest_args);
    let src_exec = call(&src_id, &source_args);
    let inner_ctx = ctx.clone();
    let inner_tool = tool.clone();
    let inner_cwd = cwd.clone();
    let run = atomcode_harness::exec::execute_nested(&ctx,cancel,cwd,src_exec,tool,Some("Move this file to the named destination and remove the source. Approval applies only to this move."));
    let source_gate = guarded::through_move_gate(source_args, &src_id, run, move |stop| {
        Box::pin(async move {
            let destination_gate = atomcode_harness::exec::execute_nested(
                &inner_ctx, stop, inner_cwd, dst_exec, inner_tool, None,
            );
            guarded::through_move_gate(dest_args, &dst_id, destination_gate, move |stop| {
                Box::pin(m.publish(fs, source, source_key, destination, stop))
            })
            .await
        })
    });
    let result = atomcode_harness::agent::as_agent(ctx.clone(), source_gate).await;
    Ok(result.unwrap_or_else(|(code, error)| json!({"code":code,"error":error})))
}
