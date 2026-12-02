//! Guarded writes through write_file. Bind reviewed arguments and require the
//! terminal's exact receipt after every result policy has returned.
use super::*;
use crate::tools::read::byte_request::filesystem_error_code;
use std::path::Path;
use std::sync::OnceLock;

struct Request {
    call_id: String,
    args: serde_json::Value,
    before: Option<String>,
    started: OnceLock<()>,
    receipt: OnceLock<(ToolResult, &'static str)>,
}

tokio::task_local! { static REQUEST: Request; }

pub(super) fn matches_request(call: &atomcode_kernel::tool::ToolCall) -> bool {
    REQUEST
        .try_with(|request| {
            request.call_id == call.id
                && serde_json::from_str::<serde_json::Value>(&call.arguments)
                    .is_ok_and(|arguments| arguments == request.args)
        })
        .unwrap_or(false)
}

/// A move must pass through two independently scoped write policies. Each
/// terminal advances the operation once, only for its original arguments.
type MoveStep = Box<
    dyn FnOnce(
            tokio_util::sync::CancellationToken,
        ) -> futures::future::BoxFuture<
            'static,
            Result<serde_json::Value, (&'static str, String)>,
        > + Send,
>;
tokio::task_local! { static MOVE_STEP: std::sync::Mutex<Option<MoveStep>>; }

pub async fn through_move_gate(
    args: serde_json::Value,
    id: &str,
    gates: impl std::future::Future<Output = ToolResult>,
    step: impl FnOnce(
            tokio_util::sync::CancellationToken,
        ) -> futures::future::BoxFuture<
            'static,
            Result<serde_json::Value, (&'static str, String)>,
        > + Send
        + 'static,
) -> Result<serde_json::Value, (&'static str, String)> {
    MOVE_STEP
        .scope(
            std::sync::Mutex::new(Some(Box::new(step))),
            through_tool(args, None, id, gates),
        )
        .await
}

pub enum Intent<'a> {
    Create,
    Replace(&'a str),
    Publish { basis_version: Option<&'a str> },
}

pub fn arguments(
    path: &Path,
    canonical: &Path,
    content: &str,
    intent: Intent<'_>,
) -> serde_json::Value {
    let mut args = json!({"file_path":path,"target_path":canonical,"content":content});
    args["write_intent"] = match intent {
        Intent::Create => "createIfAbsent",
        Intent::Replace(version) => {
            args["version"] = json!(version);
            "replaceIfVersion"
        }
        Intent::Publish { basis_version } => {
            args["diff_basis_version"] = json!(basis_version);
            "overwriteOrCreate"
        }
    }
    .into();
    args
}

pub async fn through_tool(
    args: serde_json::Value,
    before: Option<String>,
    id: &str,
    operation: impl std::future::Future<Output = ToolResult>,
) -> Result<serde_json::Value, (&'static str, String)> {
    let request = Request {
        call_id: id.to_owned(),
        args,
        before,
        started: OnceLock::new(),
        receipt: OnceLock::new(),
    };
    REQUEST
        .scope(request, async {
            let result = operation.await;
            REQUEST.with(|r| {
                if result.call_id == id && result.images.is_empty() {
                    if let Some((receipt, code)) = r.receipt.get() {
                        if receipt.is_error
                            && result.is_error
                            && (result.content == receipt.content
                                || result.content.strip_prefix("Error: ") == Some(&receipt.content))
                        {
                            return Err((*code, receipt.content.clone()));
                        }
                        if !receipt.is_error
                            && !result.is_error
                            && receipt.content == result.content
                        {
                            return serde_json::from_str(&result.content)
                                .map_err(|_| ("FS_IO_ERROR", "invalid write receipt".into()));
                        }
                    }
                }
                Err((
                    "FS_PERMISSION_DENIED",
                    if r.started.get().is_some() {
                        "write result unavailable; inspect the destination before retrying".into()
                    } else {
                        "write denied or unavailable".into()
                    },
                ))
            })
        })
        .await
}

pub(super) async fn execute(
    world: &dyn FileSystem,
    args: &str,
    ctx: &ToolContext,
) -> Option<ToolResult> {
    REQUEST.try_with(|_| ()).ok()?;
    let Ok(supplied) = serde_json::from_str::<serde_json::Value>(args) else {
        return Some(err("invalid guarded write arguments"));
    };
    let allowed = REQUEST
        .try_with(|r| r.args == supplied && r.started.set(()).is_ok())
        .ok()?;
    if !allowed {
        return Some(err(
            "guarded write arguments changed or call already consumed",
        ));
    }
    if matches!(
        supplied["write_intent"].as_str(),
        Some("moveSource" | "moveDestination")
    ) {
        let Ok(Some(step)) = MOVE_STEP.try_with(|slot| slot.lock().unwrap().take()) else {
            return Some(err("missing reviewed move operation"));
        };
        let (result, code) = match step(ctx.cancel.clone()).await {
            Ok(value) => (ok(value.to_string()), ""),
            Err((code, reason)) => (err(reason), code),
        };
        REQUEST.with(|r| {
            let _ = r.receipt.set((result.clone(), code));
        });
        return Some(result);
    }
    if supplied["write_intent"] == "deleteFile" {
        let (Some(path), Some(target)) = (
            supplied["file_path"].as_str(),
            supplied["target_path"].as_str(),
        ) else {
            return Some(err("incomplete deletion arguments"));
        };
        let expected = match &supplied["version"] {
            serde_json::Value::Null => None,
            serde_json::Value::String(version) => Some(version.as_str()),
            _ => return Some(err("invalid deletion version")),
        };
        let (result, code) = match world
            .delete_file(Path::new(path), Path::new(target), expected, &ctx.cancel)
            .await
        {
            Ok(version) => {
                let receipt = REQUEST.with(|r| json!({"before":r.before.as_deref().filter(|_| supplied["diff_basis_version"].as_str() == Some(&version))}));
                (ok(receipt.to_string()), "")
            }
            Err(e) => (err(e.to_string()), filesystem_error_code(e.kind)),
        };
        REQUEST.with(|r| {
            let _ = r.receipt.set((result.clone(), code));
        });
        return Some(result);
    }
    let (Some(path), Some(target), Some(content)) = (
        supplied["file_path"].as_str(),
        supplied["target_path"].as_str(),
        supplied["content"].as_str(),
    ) else {
        return Some(err("incomplete guarded write arguments"));
    };
    let path = Path::new(path);
    let target = Path::new(target);
    let bytes = content.as_bytes();
    let written = match supplied["write_intent"].as_str() {
        Some("createIfAbsent") => world
            .create_bytes_if_absent(path, target, bytes, &ctx.cancel)
            .await
            .map(|entry| entry.map(|info| ("create", info, false))),
        Some("replaceIfVersion") => {
            let Some(version) = supplied["version"].as_str() else {
                return Some(err("missing write version"));
            };
            world
                .replace_bytes_if_version(path, target, version, bytes, &ctx.cancel)
                .await
                .map(|info| Some(("update", info, true)))
        }
        Some("overwriteOrCreate") => world
            .publish_bytes(path, target, bytes, &ctx.cancel)
            .await
            .map(|(info, previous)| {
                let operation = if previous.is_some() {
                    "update"
                } else {
                    "create"
                };
                let has_basis = previous.is_some()
                    && previous.as_deref() == supplied["diff_basis_version"].as_str();
                Some((operation, info, has_basis))
            }),
        _ => return Some(err("unknown write intent")),
    };
    let (result, code) = match written {
        Ok(Some((operation, info, has_basis))) => {
            let result = REQUEST.with(|r| json!({
                "operation":operation,"version":info.version,
                "before":r.before.as_deref().filter(|_| has_basis),"after":content.replace("\r\n","\n")
            }));
            (ok(result.to_string()), "")
        }
        Ok(None) => (err("destination already exists"), "FS_NOT_OBSERVED"),
        Err(e) => (err(e.to_string()), filesystem_error_code(e.kind)),
    };
    REQUEST.with(|r| {
        let _ = r.receipt.set((result.clone(), code));
    });
    Some(result)
}
