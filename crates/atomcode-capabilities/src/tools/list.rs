//! `list_directory` — recursive, indented directory tree (build/VCS/cache dirs
//! skipped). Non-destructive ⇒ always `Safe`.

use super::{err, not_found_hint, ok, resolve_path};
use crate::world::{FileSystem, LocalFs};
use async_trait::async_trait;
use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

const MAX_ENTRIES: usize = 200;
const MAX_DEPTH_CAP: usize = 5;

pub struct ListDirTool {
    world: Arc<dyn FileSystem>,
    /// Where the product keeps its data: our own per-project dir is skipped
    /// in walks (plugin clones, artifacts, team worktrees).
    dirs: crate::ProductDirs,
}

#[cfg(test)]
impl Default for ListDirTool {
    fn default() -> Self {
        Self::new(crate::product_dirs::test_dirs())
    }
}

impl ListDirTool {
    /// Work on this machine's disk.
    pub fn new(dirs: crate::ProductDirs) -> Self {
        Self::with_world(Arc::new(LocalFs::unfenced()), dirs)
    }

    pub fn with_world(world: Arc<dyn FileSystem>, dirs: crate::ProductDirs) -> Self {
        Self { world, dirs }
    }
}

#[derive(Deserialize)]
struct Args {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    depth: Option<usize>,
}

#[async_trait]
impl Tool for ListDirTool {
    fn name(&self) -> &str {
        "list_directory"
    }
    fn description(&self) -> &str {
        "List a directory tree (indented; directories end with '/'). `depth` controls \
         recursion (default 2, max 5). Build/VCS/cache directories (node_modules, .git, \
         target, …) are skipped. Relative paths resolve against the working directory."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Directory to list (default: the working directory)" },
                "depth": { "type": "integer", "description": "Max recursion depth (default 2, max 5)" }
            }
        })
    }
    /// No side effects — a pure read. Makes it `parallel_safe` (concurrent
    /// execution) and allowed in plan mode.
    fn read_only_hint(&self) -> bool {
        true
    }
    // listing is non-destructive → risk() defaults to Safe.
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let a: Args = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => {
                return err(format!(
                    "list_directory: invalid arguments: {e}. Expected \
                     {{\"path\":\"<dir>\",\"depth\":<int>}} (both optional)."
                ))
            }
        };
        let raw = a.path.unwrap_or_else(|| ".".to_string());
        let root = resolve_path(&raw, &ctx.working_dir);
        let depth = a.depth.unwrap_or(2).min(MAX_DEPTH_CAP);

        match self.world.info(&root).await {
            Ok(m) if m.is_dir => {}
            Ok(m) if m.exists => {
                return err(format!(
                    "Not a directory: {}",
                    crate::pathnorm::to_display(&root)
                ))
            }
            // Denied is not missing — see the same note in `read`.
            Err(e) if e.is_denied() => return err(format!("list_directory: {e}")),
            _ => {
                return err(format!(
                    "Directory not found: {}{}",
                    crate::pathnorm::to_display(&root),
                    not_found_hint(&root, &ctx.working_dir).await
                ))
            }
        }

        let skip = crate::pathutil::skip_dir_for(&self.dirs);
        let nodes = read_tree(self.world.as_ref(), &skip, root, depth).await;
        let mut lines = Vec::new();
        render(&nodes, &nodes[0], 0, &mut lines);
        if nodes.iter().any(|node| node.left_out > 0) {
            lines.push(format!("  ... (truncated at {MAX_ENTRIES} entries)"));
        }
        ok(lines.join("\n"))
    }
}

/// One entry of the tree; the first is the listed directory itself.
struct Node {
    name: String,
    /// The directory to look into; `None` for files and skipped directories.
    dir: Option<PathBuf>,
    children: Vec<usize>,
    /// How many of its entries are not among the children.
    left_out: usize,
}

/// Read level by level, so that the entries there is room for are the ones closest to
/// the root: a large directory near the front must not hide what comes after it.
///
/// The skip-list stays here rather than in the world: `list_directory` prints
/// `target/ (skipped)`, which it could not do if the world had already dropped
/// the entry.
async fn read_tree(
    world: &dyn FileSystem,
    skip: &crate::world::SkipDir,
    root: PathBuf,
    depth: usize,
) -> Vec<Node> {
    let mut nodes = vec![Node {
        name: String::new(),
        dir: Some(root),
        children: Vec::new(),
        left_out: 0,
    }];
    let mut level = 0..1;
    let mut room = MAX_ENTRIES;
    for _ in 0..=depth {
        let mut listed = Vec::new();
        for at in level {
            let Some(dir) = &nodes[at].dir else { continue };
            // unreadable subtree → silently skip (e.g. permission denied)
            if let Ok(entries) = world.list(dir).await {
                listed.push((at, entries));
            }
        }
        let sizes: Vec<usize> = listed.iter().map(|(_, entries)| entries.len()).collect();
        let start = nodes.len();
        for ((at, entries), shown) in listed.into_iter().zip(shares(&sizes, room)) {
            nodes[at].left_out = entries.len() - shown;
            room -= shown;
            for entry in entries.into_iter().take(shown) {
                let name = entry
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                let (name, dir) = match (entry.is_dir, skip(&entry.path)) {
                    (true, true) => (format!("{name}/ (skipped)"), None),
                    (true, false) => (format!("{name}/"), Some(entry.path)),
                    (false, _) => (name, None),
                };
                let child = nodes.len();
                nodes[at].children.push(child);
                nodes.push(Node {
                    name,
                    dir,
                    children: Vec::new(),
                    left_out: 0,
                });
            }
        }
        level = start..nodes.len();
    }
    nodes
}

/// How many entries of each directory are shown when there is room for `room` in all:
/// what small ones do not need goes to the larger ones.
fn shares(sizes: &[usize], mut room: usize) -> Vec<usize> {
    let mut smallest_first: Vec<usize> = (0..sizes.len()).collect();
    smallest_first.sort_by_key(|at| sizes[*at]);
    let mut shares = vec![0; sizes.len()];
    for (served, at) in smallest_first.into_iter().enumerate() {
        shares[at] = sizes[at].min(room / (sizes.len() - served));
        room -= shares[at];
    }
    shares
}

fn render(nodes: &[Node], node: &Node, depth: usize, out: &mut Vec<String>) {
    let indent = "  ".repeat(depth);
    for child in node.children.iter().map(|at| &nodes[*at]) {
        if child.children.is_empty() && child.left_out > 0 {
            out.push(format!(
                "{indent}{} ({} entries not shown)",
                child.name, child.left_out
            ));
            continue;
        }
        out.push(format!("{indent}{}", child.name));
        render(nodes, child, depth + 1, out);
    }
    if node.left_out > 0 {
        out.push(format!("{indent}... ({} more)", node.left_out));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::tool::ToolContext;
    use tokio_util::sync::CancellationToken;

    fn ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            working_dir: dir.to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    #[tokio::test]
    async fn lists_tree_with_dirs_marked() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/main.rs"), "fn main(){}").unwrap();
        std::fs::write(d.path().join("README.md"), "# hi").unwrap();
        let r = ListDirTool::default()
            .execute(r#"{"path":"."}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("src/"), "{}", r.content);
        assert!(r.content.contains("  main.rs"), "{}", r.content);
        assert!(r.content.contains("README.md"), "{}", r.content);
    }

    /// The room goes to what is closest to the root, and to every directory of a level.
    #[tokio::test]
    async fn a_large_directory_does_not_hide_the_ones_after_it() {
        let d = tempfile::tempdir().unwrap();
        for dir in ["assets/icons", "src/ui"] {
            std::fs::create_dir_all(d.path().join(dir)).unwrap();
        }
        for i in 0..500 {
            std::fs::write(d.path().join(format!("assets/img{i:03}.svg")), "").unwrap();
        }
        std::fs::write(d.path().join("src/main.rs"), "").unwrap();
        std::fs::write(d.path().join("src/ui/a.rs"), "").unwrap();
        std::fs::write(d.path().join("zz.toml"), "").unwrap();

        let r = ListDirTool::default().execute("{}", &ctx(d.path())).await;
        let lines: Vec<&str> = r.content.lines().collect();
        for line in ["assets/", "src/", "  main.rs", "zz.toml"] {
            assert!(lines.contains(&line), "{line}: {}", r.content);
        }
        assert!(
            lines.contains(&"  ui/ (1 entries not shown)"),
            "{}",
            r.content
        );
        let images = lines.iter().filter(|l| l.contains("img")).count();
        let more = format!("  ... ({} more)", 500 - images);
        assert!(lines.contains(&more.as_str()), "{}", r.content);
        assert!(lines.last().unwrap().contains("truncated at 200"));
        assert!(lines.len() < 210, "{}", lines.len());
    }

    #[test]
    fn room_is_shared_by_need() {
        assert_eq!(shares(&[3, 100, 5], 1000), [3, 100, 5]);
        assert_eq!(shares(&[3, 100, 60], 53), [3, 25, 25]);
        assert_eq!(shares(&[500], 200), [200]);
        assert_eq!(shares(&[4, 4], 0), [0, 0]);
        assert!(shares(&[], 10).is_empty());
    }

    #[tokio::test]
    async fn skips_build_dirs() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("target")).unwrap();
        std::fs::write(d.path().join("target/junk"), "x").unwrap();
        let r = ListDirTool::default()
            .execute(r#"{"path":"."}"#, &ctx(d.path()))
            .await;
        assert!(r.content.contains("target/ (skipped)"), "{}", r.content);
        assert!(!r.content.contains("junk"), "{}", r.content);
    }

    #[tokio::test]
    async fn invalid_json_args_error() {
        let d = tempfile::tempdir().unwrap();
        let r = ListDirTool::default()
            .execute("{not valid json", &ctx(d.path()))
            .await;
        assert!(
            r.is_error,
            "malformed args must surface an error, not silently default"
        );
        assert!(r.content.contains("invalid arguments"), "{}", r.content);
    }

    #[tokio::test]
    async fn missing_dir_errors() {
        let d = tempfile::tempdir().unwrap();
        let r = ListDirTool::default()
            .execute(r#"{"path":"nope"}"#, &ctx(d.path()))
            .await;
        assert!(r.is_error);
        assert!(r.content.contains("Directory not found"), "{}", r.content);
    }

    /// Still an error, but it must carry the recovery clue — otherwise the model just guesses
    /// a different wrong path next turn (see `not_found_hint`).
    #[tokio::test]
    async fn missing_dir_error_carries_the_nearest_existing_ancestor() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("settings.gradle"), "").unwrap();
        let r = ListDirTool::default()
            .execute(r#"{"path":"app/src/main"}"#, &ctx(d.path()))
            .await;
        assert!(r.is_error);
        assert!(
            r.content.contains("Nearest existing directory"),
            "{}",
            r.content
        );
        assert!(r.content.contains("settings.gradle"), "{}", r.content);
    }
}
