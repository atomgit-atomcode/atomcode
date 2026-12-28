//! `write-guard`: `write_file` does not replace a file this conversation has
//! never looked at.
//!
//! `write_file` overwrites whole files. A model that believes a path is free —
//! because a teammate said so, or because it never checked — destroys whatever
//! is there, and an untracked file has nothing to restore it from. Seen in the
//! wild: a team member told "create the file if it does not exist" replaced a
//! 48-line notes file it had never opened.
//!
//! Deliberately narrow, after what others shipped. A read-before-every-mutation
//! policy (`edit` and patches too, plus a changed-since-read check) costs weak
//! models rounds; deepseek-harness benchmarked theirs and ships it off, and
//! opencode removed its own. `edit_file` already has to match text it has seen,
//! so only the whole-file replacement is held, and only for a file this
//! conversation has not touched at all: one successful `read_file`, `edit_file`
//! or `write_file` of the path — a partial read included — lets the write
//! through. What it asks for is knowing the file exists, not having seen all of it.
//!
//! The evidence is the session log, the one authority on what this
//! conversation did: compaction and resume keep it, and each agent — a lead,
//! its members, a `task` child — answers from its own.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use atomcode_kernel::tool::ToolResult;
use atomcode_plexus::{Context, Next, Plugin, Waterfall};
use serde_json::Value;

use crate::events::{ToolExec, ToolsExecute};
use crate::seams::{FsSvc, SessionSvc};
use crate::session::SessionEvent;

/// Tools whose successful call on a path means this conversation knows the file.
const TOUCHES: [&str; 3] = ["read_file", "edit_file", "write_file"];

struct WriteGuard {
    ctx: Context,
}

/// `path` with `.` and `..` folded away, so `./a.md` and `a.md` are one file.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn target(arguments: &str, working_dir: &Path) -> Option<PathBuf> {
    let args: Value = serde_json::from_str(arguments).ok()?;
    let raw = args.get("file_path")?.as_str()?;
    Some(normalized(&atomcode_capabilities::tools::resolve_path(
        raw,
        working_dir,
    )))
}

/// Whether this conversation has successfully read, edited or written `path`.
fn touched(events: &[crate::session::LoggedEvent], path: &Path, working_dir: &Path) -> bool {
    // Calls on it whose result is still to come. A result belongs to the latest call of
    // its id: Ollama numbers the calls of every answer from 0 again, and one that failed
    // once made every later call of that number count as failed.
    let mut open = std::collections::HashSet::new();
    for logged in events {
        match &logged.event {
            SessionEvent::ToolStarted { call, .. } => {
                if TOUCHES.contains(&call.name.as_str())
                    && target(&call.arguments, working_dir).as_deref() == Some(path)
                {
                    open.insert(call.id.as_str());
                } else {
                    open.remove(call.id.as_str());
                }
            }
            SessionEvent::ToolResultLogged {
                call_id, is_error, ..
            } => {
                if open.remove(call_id.as_str()) && !is_error {
                    return true;
                }
            }
            _ => {}
        }
    }
    !open.is_empty()
}

/// Whether a file is there with something in it to lose. A directory is not written over
/// either, but reading it first would not change that: the tool says what is wrong.
async fn has_content(ctx: &Context, path: &Path) -> bool {
    match crate::agent::scoped(ctx).service::<FsSvc>() {
        Some(fs) => fs
            .info(path)
            .await
            .is_ok_and(|info| info.exists && !info.is_dir && info.len > 0),
        None => tokio::fs::metadata(path)
            .await
            .is_ok_and(|meta| !meta.is_dir() && meta.len() > 0),
    }
}

#[async_trait]
impl Waterfall<ToolsExecute> for WriteGuard {
    async fn handle(&self, exec: &mut ToolExec, next: Next<'_, ToolsExecute>) -> ToolResult {
        if exec.call.name != "write_file"
            || (crate::exec::is_nested_call(&exec.call.id)
                && atomcode_capabilities::tools::WriteFileTool::has_bound_request(&exec.call))
        {
            return next.run(exec).await;
        }
        let Some(path) = target(&exec.call.arguments, &exec.working_dir) else {
            return next.run(exec).await;
        };
        let Some(session) = crate::agent::scoped(&self.ctx).service::<SessionSvc>() else {
            return next.run(exec).await;
        };
        if !has_content(&self.ctx, &path).await
            || session.read_events(|events| touched(events, &path, &exec.working_dir))
        {
            return next.run(exec).await;
        }
        ToolResult {
            call_id: exec.call.id.clone(),
            content: format!(
                "write_file refused: {} already exists and this conversation has not read it, \
                 so writing would replace content you have not seen. Read it with read_file \
                 first (then write it whole if you still mean to), or change part of it with \
                 edit_file. Nothing was written.",
                atomcode_capabilities::pathnorm::to_display(&path)
            ),
            is_error: true,
            images: vec![],
        }
    }
}

pub struct WriteGuardPlugin;

#[async_trait]
impl Plugin for WriteGuardPlugin {
    fn name(&self) -> &'static str {
        "write-guard"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools"]
    }
    fn description(&self) -> &'static str {
        "refuse a write_file over an existing file this conversation has not read, edited or written"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let _ = ctx.on_waterfall::<ToolsExecute>(Arc::new(WriteGuard { ctx: ctx.clone() }), false);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{normalized, touched};
    use crate::session::{SessionEvent, SessionLog};
    use std::path::Path;

    /// `ollama_call_0` is the first call of every answer. That one of them failed says
    /// nothing of the next.
    #[test]
    fn a_call_id_used_again_is_another_call() {
        let log = SessionLog::new("s");
        let call = |name: &str, file: &str, is_error| {
            log.append(SessionEvent::ToolStarted {
                turn: 1,
                round: 1,
                call: atomcode_kernel::tool::ToolCall {
                    id: "ollama_call_0".into(),
                    name: name.into(),
                    arguments: serde_json::json!({ "file_path": file }).to_string(),
                },
            });
            log.append(SessionEvent::ToolResultLogged {
                turn: 1,
                round: 1,
                call_id: "ollama_call_0".into(),
                content: String::new(),
                is_error,
                images: Vec::new(),
            });
        };
        let known =
            || log.read_events(|events| touched(events, Path::new("/w/notes.md"), Path::new("/w")));
        call("write_file", "notes.md", true);
        call("read_file", "other.md", false);
        assert!(!known());
        call("read_file", "notes.md", false);
        assert!(known());
        call("edit_file", "notes.md", true);
        assert!(known());
    }

    #[test]
    fn dot_segments_name_one_file() {
        assert_eq!(normalized(Path::new("/w/./a.md")), Path::new("/w/a.md"));
        assert_eq!(
            normalized(Path::new("/w/sub/../a.md")),
            Path::new("/w/a.md")
        );
    }
}
