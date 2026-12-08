//! A host byte read goes through the installed read_file tool. Only its terminal
//! can supply bytes, and they stay local until the complete result policy returns.
use super::*;
use crate::world::FileSystem;
use std::path::Path;
use std::sync::OnceLock;

#[derive(Copy, Clone, serde::Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum ByteRead {
    Stat,
    Watch,
    Lstat,
    ListNames,
    Whole { limit: u64 },
    Range { offset: u64, length: u64 },
}

impl ByteRead {
    pub fn arguments(self, path: &Path, canonical: &Path) -> serde_json::Value {
        json!({"file_path": path, "target_path": canonical, "byte_read": self})
    }

    /// Returns base64 only after all result filters agree with the content.
    pub async fn through_tool(
        self,
        path: &Path,
        canonical: &Path,
        call_id: &str,
        operation: impl std::future::Future<Output = ToolResult>,
    ) -> Result<String, (&'static str, String)> {
        let state = Request {
            args: self.arguments(path, canonical),
            path: path.to_owned(),
            canonical: canonical.to_path_buf(),
            read: self,
            bytes: OnceLock::new(),
            failure: OnceLock::new(),
        };
        REQUEST
            .scope(state, async {
                let result = operation.await;
                if result.call_id != call_id || !result.images.is_empty() {
                    return Err(("FS_IO_ERROR", "invalid byte read result".into()));
                }
                if result.is_error {
                    let failure = REQUEST.with(|request| {
                        request
                            .failure
                            .get()
                            .filter(|(_, why)| {
                                why == &result.content
                                    || result.content.strip_prefix("Error: ") == Some(why.as_str())
                            })
                            .cloned()
                    });
                    return Err(failure.unwrap_or((
                        "FS_PERMISSION_DENIED",
                        "byte read denied or unavailable".into(),
                    )));
                }
                REQUEST.with(|request| {
                    let bytes = request.bytes.get().ok_or_else(|| {
                        (
                            "FS_PERMISSION_DENIED",
                            "native byte read did not run".to_owned(),
                        )
                    })?;
                    if result.content != preview(bytes) {
                        return Err((
                            "FS_PERMISSION_DENIED",
                            "byte read withheld by result policy".into(),
                        ));
                    }
                    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
                })
            })
            .await
    }
}

struct Request {
    args: serde_json::Value,
    read: ByteRead,
    path: std::path::PathBuf,
    canonical: std::path::PathBuf,
    bytes: OnceLock<Vec<u8>>,
    failure: OnceLock<(&'static str, String)>,
}
tokio::task_local! { static REQUEST: Request; }

fn failure(code: &'static str, reason: impl Into<String>) -> ToolResult {
    let result = err(reason.into());
    REQUEST.with(|r| {
        let _ = r.failure.set((code, result.content.clone()));
    });
    result
}

fn preview(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.into(),
        Err(_) => bytes.escape_ascii().to_string().into(),
    }
}

pub(super) async fn execute(world: &dyn FileSystem, args: &str) -> Option<ToolResult> {
    let spec = REQUEST
        .try_with(|r| {
            (serde_json::from_str::<serde_json::Value>(args)
                .ok()
                .as_ref()
                == Some(&r.args))
            .then_some(r.read)
        })
        .ok()?;
    Some(match spec {
        None => err("byte read arguments changed"),
        Some(spec) => {
            let (path, canonical) = REQUEST.with(|r| (r.path.clone(), r.canonical.clone()));
            let current = if matches!(spec, ByteRead::Lstat) {
                world.canonical_entry(&path).await
            } else {
                world.canonicalize(&path).await
            };
            if current.as_ref().ok() != Some(&canonical) {
                return Some(failure(
                    "FS_STALE_VERSION",
                    "filesystem target changed during review",
                ));
            }
            let bytes = match spec {
                ByteRead::Watch | ByteRead::Stat | ByteRead::Lstat => {
                    (if matches!(spec, ByteRead::Lstat) {
                        world.entry_info(&canonical).await
                    } else {
                        world.versioned_info(&canonical).await
                    })
                    .and_then(|observation| {
                        serde_json::to_vec(&observation)
                            .map(Some)
                            .map_err(crate::world::FsError::io)
                    })
                }
                ByteRead::ListNames => world.list(&canonical).await.and_then(|entries| {
                    let names = entries
                        .iter()
                        .map(|entry| {
                            entry
                                .path
                                .file_name()
                                .and_then(|name| name.to_str())
                                .ok_or_else(|| {
                                    crate::world::FsError::io("directory entry is not UTF-8")
                                })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    serde_json::to_vec(&names)
                        .map(Some)
                        .map_err(crate::world::FsError::io)
                }),
                ByteRead::Whole { limit } => {
                    world
                        .read_bytes_bounded(&canonical, limit.min(MAX_IN_MEMORY_BYTES))
                        .await
                }
                ByteRead::Range { offset, length } if length <= MAX_IN_MEMORY_BYTES => world
                    .read_byte_range(&canonical, offset, length)
                    .await
                    .map(Some),
                ByteRead::Range { .. } => {
                    return Some(failure(
                        "FS_TOO_LARGE",
                        "byte range exceeds the native read limit",
                    ))
                }
            };
            match bytes {
                Ok(Some(bytes)) => {
                    let result = ok(preview(&bytes).into_owned());
                    if REQUEST.with(|r| r.bytes.set(bytes).is_err()) {
                        return Some(err("byte read already consumed"));
                    }
                    result
                }
                Ok(None) => failure("FS_TOO_LARGE", "file exceeds byte read limit"),
                Err(e) => failure(filesystem_error_code(e.kind), e.to_string()),
            }
        }
    })
}

/// Stable DSH error taxonomy for native filesystem failures.
pub fn filesystem_error_code(kind: crate::world::FsErrorKind) -> &'static str {
    use crate::world::FsErrorKind::*;
    match kind {
        SameTarget => "FS_SAME_TARGET",
        AlreadyExists => "FS_NOT_OBSERVED",
        Aborted => "FS_ABORTED",
        StaleVersion => "FS_STALE_VERSION",
        NotFound => "FS_NOT_FOUND",
        NotAFile => "FS_NOT_REGULAR_FILE",
        NotADirectory => "FS_NOT_DIRECTORY",
        Denied => "FS_PERMISSION_DENIED",
        NotText => "FS_NOT_TEXT",
        Io => "FS_IO_ERROR",
    }
}
