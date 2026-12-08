//! Tool presentation shared by live updates, replay, and permission requests.

use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    Other,
}

pub(super) struct Location {
    pub path: PathBuf,
    pub line: Option<u32>,
}

pub(super) struct ToolDisplay {
    pub title: String,
    pub kind: Kind,
    pub locations: Vec<Location>,
    pub raw_input: Option<Value>,
}

impl ToolDisplay {
    pub fn from_arguments(name: &str, arguments: &str, cwd: Option<&Path>) -> Self {
        let raw_input = super::replay::raw_input_from_arguments(arguments);
        let args = raw_input.as_ref().unwrap_or(&Value::Null);
        let text = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        };
        let (kind, action, detail) = match name {
            "read_file" => (Kind::Read, "Read", text("file_path")),
            "open_file" => (Kind::Read, "Open", text("file_path")),
            "list_directory" => (Kind::Read, "List", text("path")),
            "import_patch" => (Kind::Read, "Import patch", text("file_path")),
            "fetch_output" | "read_artifact" | "git_status" => (Kind::Read, name, None),
            "edit_file" => (Kind::Edit, "Edit", text("file_path")),
            "write_file" => (Kind::Edit, "Write", text("file_path")),
            "search_replace" => (Kind::Edit, "Replace", text("search")),
            "apply_patch" => (Kind::Edit, "Apply patch", None),
            "parallel_edit" => (Kind::Edit, "Edit files in parallel", None),
            "delete_file" => (Kind::Delete, "Delete", text("file_path")),
            "move_file" | "rename_file" => (Kind::Move, "Move", text("file_path")),
            "grep" | "glob" | "ast_grep" => (Kind::Search, "Search for", text("pattern")),
            "web_search" => (Kind::Search, "Search the web for", text("query")),
            "web_fetch" => (Kind::Fetch, "Fetch", text("url")),
            "bash" | "bash_start" | "powershell" | "pwsh" => (
                Kind::Execute,
                "Run",
                text("command").or_else(|| text("cmd")),
            ),
            "bash_poll" => (Kind::Read, "Check command", text("job_id")),
            "bash_stop" => (Kind::Execute, "Stop command", text("job_id")),
            "todowrite" | "todo" => (Kind::Think, "Update plan", None),
            "report_finding" => (Kind::Other, "Report", text("title")),
            _ => (Kind::Other, name, None),
        };
        let title = match detail.and_then(display_detail) {
            Some(detail) => format!("{action} {detail}"),
            None => action.to_owned(),
        };
        let locations = match name {
            "read_file" => {
                let path = text("file_path");
                match args
                    .get("ranges")
                    .and_then(Value::as_array)
                    .filter(|r| !r.is_empty())
                {
                    Some(ranges) => ranges
                        .iter()
                        .filter_map(|range| location(path, line(range.get("offset")), cwd))
                        .collect(),
                    None => location(path, line(args.get("offset")), cwd)
                        .into_iter()
                        .collect(),
                }
            }
            "report_finding" => location(text("file_path"), line(args.get("line_start")), cwd)
                .into_iter()
                .collect(),
            "edit_file" | "write_file" | "delete_file" | "import_patch" | "open_file" => {
                location(text("file_path"), None, cwd).into_iter().collect()
            }
            "apply_patch" => args
                .get("file_paths")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|path| location(path.as_str(), None, cwd))
                .collect(),
            "parallel_edit" => args
                .get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|entry| location(entry.get("path").and_then(Value::as_str), None, cwd))
                .collect(),
            _ => Vec::new(),
        };
        Self {
            title,
            kind,
            locations,
            raw_input,
        }
    }
}

/// Preview only the proposal already present in the approval payload. The
/// affected file's previous contents and any actual write are separate facts.
pub(super) fn proposed_edit(name: &str, args: Option<&Value>) -> Option<String> {
    let args = args?;
    let text = |field| {
        args.get(field)
            .and_then(Value::as_str)
            .map(preview_fragment)
    };
    match name {
        "edit_file" => Some(format!(
            "Proposed replacement fragment\n\nBefore:\n{}\n\nAfter:\n{}",
            text("old_string")?,
            text("new_string")?,
        )),
        "write_file" => Some(format!(
            "Proposed full file contents\n\n{}",
            text("content")?
        )),
        "search_replace" => Some(format!(
            "Proposed search and replacement\n\nSearch:\n{}\n\nReplacement:\n{}",
            text("search")?,
            text("replace")?,
        )),
        _ => None,
    }
}

fn preview_fragment(text: &str) -> String {
    const MAX_BYTES: usize = 4096;
    if text.len() <= MAX_BYTES {
        return text.to_owned();
    }
    format!(
        "{}\n[Preview truncated]",
        &text[..text.floor_char_boundary(MAX_BYTES)]
    )
}

fn location(path: Option<&str>, line: Option<u32>, cwd: Option<&Path>) -> Option<Location> {
    let path =
        path.filter(|path| !path.is_empty() && !path.contains("://") && !path.contains('\0'))?;
    let path = match cwd {
        Some(cwd) => atomcode_capabilities::tools::resolve_path(path, cwd),
        None => Path::new(path).to_owned(),
    };
    path.is_absolute().then_some(Location { path, line })
}

fn line(value: Option<&Value>) -> Option<u32> {
    u32::try_from(value?.as_u64()?)
        .ok()
        .filter(|line| *line > 0)
}

fn display_detail(value: &str) -> Option<String> {
    let line = value.lines().find(|line| !line.trim().is_empty())?.trim();
    let mut chars = line.chars().filter(|ch| !ch.is_control());
    let mut detail: String = chars.by_ref().take(120).collect();
    if chars.next().is_some() || value.lines().count() > 1 {
        detail.push('…');
    }
    (!detail.is_empty()).then_some(detail)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::ToolDisplay;

    #[test]
    fn both_wire_generations_describe_the_same_file_and_line() {
        let cwd = std::env::temp_dir();
        let arguments = r#"{"file_path":"src/main.rs","offset":7}"#;
        let first = super::super::translate::tool_call(
            "read",
            ToolDisplay::from_arguments("read_file", arguments, Some(&cwd)),
            agent_client_protocol::schema::v1::ToolCallStatus::InProgress,
        );
        let second = super::super::v2::tool_update(
            "read",
            ToolDisplay::from_arguments("read_file", arguments, Some(&cwd)),
        );
        for update in [
            serde_json::to_value(first).unwrap(),
            serde_json::to_value(second).unwrap(),
        ] {
            assert_eq!(update["kind"], "read");
            assert_eq!(update["title"], "Read src/main.rs");
            assert_eq!(
                Path::new(update["locations"][0]["path"].as_str().unwrap()),
                cwd.join("src/main.rs")
            );
            assert_eq!(update["locations"][0]["line"], 7);
            assert_eq!(update["rawInput"]["offset"], 7);
        }
    }
}
