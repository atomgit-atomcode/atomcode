//! `WriteApprovalGate` — workspace-aware, per-path approval for file-mutation tools.
//!
//! ## Why
//!
//! The generic [`ApprovalMiddleware`] made "总是 / Always" on an edit a TOOL-WIDE grant (key
//! `edit_file::`), so one approval silently covered every later write this session — to ANY
//! path, including `~/.ssh/authorized_keys` / `.env` / `/etc/...`. The required policy is:
//! - AUTO-APPROVED in-workspace non-sensitive writes (no prompt at all), and
//! - scoped "Always" PER CANONICAL DIRECTORY for out-of-workspace writes, while
//! - treating SENSITIVE writes as un-grantable (prompt every time, never remembered).
//!
//! This gate implements that policy in the current middleware. It fully OWNS approval for the write
//! tools — returning [`Allow`](BeforeOutcome::Allow) / [`Deny`](BeforeOutcome::Deny) for every
//! write call so the generic [`ApprovalMiddleware`] never double-prompts them — exactly how
//! [`SensitivePathGate`] owns sensitive-READ approval. **Register it BEFORE
//! [`ApprovalMiddleware`]** so its `Allow` short-circuits the prompt (the `before` chain stops
//! at the first `Allow`).
//!
//! ## Policy (per the 2026-06-20 product decision)
//!
//! | target | behavior |
//! |---|---|
//! | sensitive path (any location) | prompt EVERY time, never remembered |
//! | in-workspace, non-sensitive | auto-approve, no prompt |
//! | out-of-workspace, non-sensitive | prompt; "Always" remembered PER canonical DIRECTORY across `edit_file`/`write_file` (codex `grant_root` style — one approval covers sibling writes in that folder) or PER tool (`search_replace`/`parallel_edit_files`, which have no single target file) |
//!
//! Sensitivity is checked FIRST, so an in-workspace `.env` / `id_rsa` still prompts. New files
//! (not yet on disk) are classified by their deepest EXISTING ancestor, and `..` escapes are
//! rejected because both sides are canonicalized before the prefix check.
//!
//! [`ApprovalMiddleware`]: super::approval::ApprovalMiddleware
//! [`SensitivePathGate`]: super::sensitive_path::SensitivePathGate

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use async_trait::async_trait;
use atomcode_kernel::middleware::{BeforeOutcome, ToolMiddleware};
use atomcode_kernel::request::RequestCtx;
use atomcode_kernel::tool::{Tool, ToolCall};
use serde::Deserialize;

use super::approval::{
    ApprovalRequest, InMemoryPermissionStore, PermissionDecision, PermissionStore, APPROVAL_KIND,
};
use super::resolve_path;
use super::sensitive_path::SensitivePaths;

/// The file-mutation tools this gate owns. Anything else falls through to the normal flow.
const WRITE_TOOLS: &[&str] = &[
    "apply_patch",
    "edit_file",
    "write_file",
    "search_replace",
    "parallel_edit_files",
];

pub fn is_write_tool(name: &str) -> bool {
    WRITE_TOOLS.contains(&name)
}

/// The raw target path(s) a write call would touch, parsed from its args. Empty on a parse
/// failure (→ the gate prompts rather than silently auto-approving an unparseable call) or for
/// a non-write tool. For `search_replace` the "target" is its search ROOT (`path`, default the
/// working dir `.`), since it edits every match under that root.
fn write_targets(tool: &str, args: &str) -> Vec<String> {
    match tool {
        "apply_patch" => super::target_arg_values(args),
        "edit_file" | "write_file" => {
            #[derive(Deserialize)]
            struct P {
                file_path: String,
            }
            serde_json::from_str::<P>(args)
                .ok()
                .map(|p| vec![p.file_path])
                .unwrap_or_default()
        }
        "search_replace" => {
            #[derive(Deserialize)]
            struct P {
                #[serde(default)]
                path: Option<String>,
            }
            serde_json::from_str::<P>(args)
                .ok()
                .map(|p| vec![p.path.unwrap_or_else(|| ".".to_string())])
                .unwrap_or_default()
        }
        "parallel_edit_files" => {
            #[derive(Deserialize)]
            struct F {
                path: String,
            }
            #[derive(Deserialize)]
            struct P {
                files: Vec<F>,
            }
            serde_json::from_str::<P>(args)
                .ok()
                .map(|p| p.files.into_iter().map(|f| f.path).collect())
                .unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// Why a call to one of our tools cannot name what it writes: the arguments lack the path,
/// or are not what the tool takes. The tool would refuse them too, so there is nothing to
/// ask a person about — a prompt without a target only asks them to approve a mistake.
/// `apply_patch` is left out: its paths are in the patch text, which only the tool reads.
fn unusable_arguments(tool: &str, args: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct File {
        file_path: String,
    }
    #[derive(Deserialize)]
    struct Search {
        #[serde(default, rename = "path")]
        _path: Option<String>,
    }
    #[derive(Deserialize)]
    struct Edit {
        #[serde(rename = "path")]
        _path: String,
    }
    #[derive(Deserialize)]
    struct Edits {
        #[serde(rename = "files")]
        _files: Vec<Edit>,
    }
    let error = match tool {
        "edit_file" | "write_file" => match serde_json::from_str::<File>(args) {
            Ok(file) if file.file_path.trim().is_empty() => "`file_path` is empty".to_string(),
            parsed => parsed.err()?.to_string(),
        },
        "search_replace" => serde_json::from_str::<Search>(args).err()?.to_string(),
        "parallel_edit_files" => serde_json::from_str::<Edits>(args).err()?.to_string(),
        _ => return None,
    };
    Some(format!(
        "{tool}: invalid arguments: {error}. Nothing was written; call it again with the path to write."
    ))
}

/// The canonical system temp roots (`$TMPDIR` / `/var/folders/...` on macOS, and `/tmp`).
/// Process-stable (a mid-run `$TMPDIR` change is intentionally not observed — matches the
/// codex writable-roots model). Empty if neither canonicalizes (→ nothing is temp → prompt).
static TEMP_ROOTS: LazyLock<Vec<PathBuf>> = LazyLock::new(|| {
    [std::env::temp_dir(), PathBuf::from("/tmp")]
        .iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect()
});

// ---- why this gate does not go through [`crate::world`] --------------------
//
// The world seam exists so containment is a boundary rather than a rule tools
// cooperate with, and a gate that canonicalises on the host while the tool it
// guards writes through a remote world would be checking one machine and
// permitting another. That argument does not reach these four call sites,
// because none of them is asking the world a question it owns:
//
// * `TEMP_ROOTS` resolves `$TMPDIR` / `/tmp` — the *host's* scratch space, and
//   the reason a write there needs no prompt. A remote world's temp dir is a
//   different fact that this exemption is not about.
// * `canonical_dir_key` computes a session-grant KEY. Like `edit`'s path lock,
//   it is an identity, not a claim about what is on disk.
// * `path_in_workspace` / `path_under_any` ask "is this inside the workspace" —
//   which a fenced world already answers, and answers more strongly: it refuses
//   at `write_bytes` whatever this gate decided upstream. The two can disagree
//   (a gate keyed on `cwd`, a world keyed on its configured root), but only in
//   the safe direction — the gate is upstream, so a write it waves through can
//   still be denied by the world, never the reverse.
//
// So what is left here is approval *UX* policy — when to prompt, what a grant
// covers — and that is host-local by nature. Containment lives in the world.
// Threading a world through these would duplicate the world's own check in a
// second place, which is how two containment rules start disagreeing.

/// True if `raw` (resolved against `cwd`) lands inside ANY of `roots`: judged by its real
/// path, a file still to be made by where it would be made, so a path that escapes every
/// root via `..` or a symlink is correctly NOT matched.
fn path_under_any(raw: &str, cwd: &Path, roots: &[PathBuf]) -> bool {
    if roots.is_empty() {
        return false;
    }
    crate::pathutil::landing_path(&resolve_path(raw, cwd))
        .is_ok_and(|real| roots.iter().any(|root| real.starts_with(root)))
}

/// True iff `raw` (resolved against `cwd`) lands INSIDE the workspace. Handles a not-yet-created
/// file by canonicalizing its deepest EXISTING ancestor, and rejects `..` escapes because both
/// the root and the (existing-prefix of the) target are canonicalized before the prefix check —
/// a purely lexical `starts_with` would let `ws/../etc` through. CONSERVATIVE: an
/// un-canonicalizable root returns `false` (→ defer to the prompt).
pub(crate) fn path_in_workspace(raw: &str, cwd: &Path) -> bool {
    match std::fs::canonicalize(cwd) {
        Ok(root) => path_under_any(raw, cwd, std::slice::from_ref(&root)),
        Err(_) => false,
    }
}

/// True if `raw` (resolved against `cwd`) lands inside the SYSTEM TEMP DIR (`/tmp` or
/// `$TMPDIR`). Mirrors codex's default writable roots — scratch/temp writes need no approval.
/// Sensitive targets are still gated upstream; `/tmp/../etc/x` canonicalizes OUT of temp and
/// is NOT matched.
pub(crate) fn path_in_temp_dir(raw: &str, cwd: &Path) -> bool {
    path_under_any(raw, cwd, &TEMP_ROOTS)
}

/// The session-grant key fragment for an out-of-workspace, non-sensitive write:
/// the canonical PARENT DIRECTORY of the target (codex `grant_root` style). Scoping
/// to the folder — not the exact file — means approving one write under a directory
/// covers sibling writes in that same directory this session (e.g. several report
/// files under `~/Downloads/…`), without opening any other location.
pub(crate) fn canonical_dir_key(raw: &str, cwd: &Path) -> String {
    let resolved = resolve_path(raw, cwd);
    // Scope to the parent directory. It USUALLY exists even when the file being
    // created does not — but not always: the model may create a brand-new folder
    // and write into it. A plain `canonicalize().unwrap_or(dir)` would then key
    // the FIRST write (folder absent) on the lexical path and every LATER write
    // (folder now created) on the canonical one, so "always allow this folder"
    // was granted under one key and checked under another — and kept asking
    // (reported bug). Canonicalize the deepest ANCESTOR that exists and append
    // the not-yet-created tail lexically — stable across the folder's creation
    // AS LONG AS the folder is created as a real directory (which the write
    // tools do: `create_dir_all`), so the created dir's canonical form is the
    // canonical-ancestor plus that same tail. A `..`/`.` in the not-yet-created
    // tail, or a component later replaced by a SYMLINK (e.g. a `bash` gate reuse
    // where the model `ln -s`es the dir before writing), genuinely changes the
    // directory's identity and may still re-prompt — those are not the common
    // create-then-write case this targets.
    let dir = resolved.parent().map(Path::to_path_buf).unwrap_or(resolved);
    canonicalize_existing_prefix(&dir)
        .to_string_lossy()
        .into_owned()
}

/// `path` canonicalized as far as it exists: the canonical form of its deepest
/// EXISTING ancestor, with the remaining (not-yet-created) components appended
/// lexically. Unlike `canonicalize().unwrap_or(path)`, the result does not flip
/// between the lexical and the canonical spelling the moment the directory is
/// created — which is what makes it usable as a stable session-grant key across
/// a create-then-write sequence. The ancestor walk climbs by `parent()`, the
/// same way [`path_under_any`] does.
fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut ancestor = path;
    loop {
        if let Ok(canon) = std::fs::canonicalize(ancestor) {
            // The part of `path` below the deepest existing ancestor. `ancestor`
            // came from `path`'s own `parent()` chain, so it is always a prefix.
            // An empty tail (the whole path exists) must leave `canon` untouched
            // — `join("")` would append a trailing separator and desync the key.
            return match path.strip_prefix(ancestor) {
                Ok(tail) if !tail.as_os_str().is_empty() => canon.join(tail),
                _ => canon,
            };
        }
        match ancestor.parent() {
            Some(parent) => ancestor = parent,
            // No ancestor canonicalizes (e.g. a relative path with no existing
            // prefix): fall back to the lexical path, as before.
            None => return path.to_path_buf(),
        }
    }
}

/// Grant key for an out-of-workspace write. Free fn (no `self`) so it can run inside
/// the off-thread, bounded classification in `before()`.
///
/// `edit_file`/`write_file` (a single target) share the `writedir::` namespace keyed by
/// the target's canonical directory — so "always" covers BOTH write tools writing to
/// that folder this session, but not other folders. The bulk / multi-file tools have no
/// single target and stay tool-wide.
fn grant_key(tool: &str, targets: &[String], cwd: &Path) -> String {
    if matches!(tool, "edit_file" | "write_file") && targets.len() == 1 {
        format!("writedir::{}", canonical_dir_key(&targets[0], cwd))
    } else {
        // No single target file → tool-wide (v1 routed these to its un-scoped tier).
        format!("{tool}::")
    }
}

/// Workspace-aware, per-path approval gate for the file-mutation tools. Clone-cheap (Arc-backed
/// store + cwd handle).
pub struct WriteApprovalGate {
    store: Arc<dyn PermissionStore>,
    /// LIVE working dir — the same handle the kernel reads per call, so a `/cd` moves the
    /// in-workspace boundary with it. Grant keys are canonicalized to ABSOLUTE paths, so a
    /// remembered out-of-workspace grant survives a `/cd`.
    cwd: Arc<RwLock<PathBuf>>,
    /// Auto-accept-edits flag (SetMode(AcceptEdits)). While set, NON-sensitive edits
    /// auto-approve with no prompt; sensitive paths still prompt every time. Defaults
    /// to a private always-false Arc for construction sites that have no mode concept.
    accept_edits: Arc<std::sync::atomic::AtomicBool>,
    kind: String,
    sensitive: SensitivePaths,
}

impl WriteApprovalGate {
    /// Gate over the LIVE (mutable) working dir handle.
    pub fn new(cwd: Arc<RwLock<PathBuf>>, sensitive: SensitivePaths) -> Self {
        Self::with_store(cwd, Arc::new(InMemoryPermissionStore::new()), sensitive)
    }

    /// Gate over a FIXED workspace root (assemblies that pin an immutable working dir).
    pub fn pinned(root: PathBuf, sensitive: SensitivePaths) -> Self {
        Self::new(Arc::new(RwLock::new(root)), sensitive)
    }

    /// Use a caller-supplied (e.g. shared / persisted) grant store.
    pub fn with_store(
        cwd: Arc<RwLock<PathBuf>>,
        store: Arc<dyn PermissionStore>,
        sensitive: SensitivePaths,
    ) -> Self {
        Self {
            store,
            cwd,
            accept_edits: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            kind: APPROVAL_KIND.to_string(),
            sensitive,
        }
    }

    /// Wire the shared auto-accept-edits flag (from `CodingParts::accept_edits`). When
    /// set, non-sensitive edits auto-approve without a prompt. Builder so the existing
    /// constructors stay source-compatible.
    pub fn with_accept_edits(mut self, accept_edits: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.accept_edits = accept_edits;
        self
    }

    /// Round-trip the driver for an approval decision (same wire shape as [`ApprovalMiddleware`],
    /// so the existing prompt UI renders it unchanged).
    async fn prompt(
        &self,
        call: &ToolCall,
        tool: &Arc<dyn Tool>,
        rt: &RequestCtx,
    ) -> PermissionDecision {
        let payload = serde_json::to_value(ApprovalRequest {
            call_id: call.id.clone(),
            tool: tool.name().to_string(),
            args: call.arguments.clone(),
            reason: None,
            allow_all_bash: false,
        })
        .unwrap_or(serde_json::Value::Null);
        PermissionDecision::from_value(&rt.request(&self.kind, payload).await)
    }

    /// Prompt for a sensitive write and NEVER remember it — every call re-prompts (v1's
    /// un-grantable posture). Both allow-once and allow-always proceed without storing a grant.
    async fn prompt_unremembered(
        &self,
        call: &ToolCall,
        tool: &Arc<dyn Tool>,
        rt: &RequestCtx,
    ) -> BeforeOutcome {
        match self.prompt(call, tool, rt).await {
            PermissionDecision::AllowOnce
            | PermissionDecision::AllowAlways
            | PermissionDecision::AllowAlwaysAll => BeforeOutcome::Allow {
                reason: Some("sensitive write approved (not remembered)".into()),
            },
            PermissionDecision::Deny => BeforeOutcome::deny(format!(
                "writing a sensitive path needs approval and was denied: {}",
                tool.name()
            )),
        }
    }
}

/// What the write-approval policy says about one call.
///
/// The judgement alone — who is asked, and how the answer is remembered, belongs
/// to whoever wears the shell. The kernel [`ToolMiddleware`] below keeps its own
/// `PermissionStore`; the harness `tool-write-approval` row hands the same
/// verdict to the `approval` seam, whose store is shared with every other gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteVerdict {
    /// Not a write tool — defer to the ordinary flow.
    NotOurs,
    /// Authorized without asking, and why.
    Allow(&'static str),
    /// Refuse without asking: the call names no target, and this says why.
    Invalid(String),
    /// Ask a person.
    Ask {
        /// Whether "allow always" may be offered.
        ///
        /// `false` for a sensitive target (a key, a `.env`): those are asked
        /// EVERY time. Offering to remember a permission that will be asked for
        /// again tells the person something untrue about what they just granted.
        grantable: bool,
        /// What an `allow always` is remembered against — a canonical path for a
        /// single-file write, the tool alone for a bulk one. Empty when not
        /// grantable.
        scope: String,
    },
}

/// The write-approval verdict for one call.
///
/// `cwd` is `None` when the caller could not read the working directory (a
/// poisoned lock). That is not an error, it is a narrower question: relative
/// targets cannot be resolved, so anything that already looks sensitive in the
/// raw arguments is asked about un-grantably, and everything else defers.
pub async fn write_verdict(
    sensitive: &SensitivePaths,
    tool_name: &str,
    arguments: &str,
    cwd: Option<&Path>,
    accept_edits: bool,
) -> WriteVerdict {
    if !is_write_tool(tool_name) {
        return WriteVerdict::NotOurs;
    }
    if let Some(why) = unusable_arguments(tool_name, arguments) {
        return WriteVerdict::Invalid(why);
    }
    // Cheap raw-args sensitivity check (no cwd needed) — catches absolute / `~`-prefixed
    // sensitive paths via substring. Done first so even a poisoned cwd lock still prompts them.
    let raw_sensitive = sensitive.references(arguments);
    let ungrantable = WriteVerdict::Ask {
        grantable: false,
        scope: String::new(),
    };
    let Some(cwd) = cwd else {
        return if raw_sensitive {
            ungrantable
        } else {
            WriteVerdict::NotOurs
        };
    };

    let targets = write_targets(tool_name, arguments);

    // Sensitive target → ask EVERY time. Classify on the RESOLVED path (catches relative
    // `.ssh/...`, Windows `..\.ssh\..`, system-protected prefixes that the raw substring
    // form misses). Checked BEFORE the workspace shortcut so an in-workspace `.env` still asks.
    if raw_sensitive
        || targets
            .iter()
            .any(|t| sensitive.path_is_sensitive(&resolve_path(t, cwd)))
    {
        return ungrantable;
    }

    // Auto-accept-edits: a non-sensitive edit auto-approves with NO prompt (sensitive was
    // handled above and still asks). Only the write tools this gate owns — bash still flows
    // to the ordinary approval path.
    if accept_edits {
        return WriteVerdict::Allow("accept-edits mode");
    }

    // Classification CANONICALIZES paths (filesystem syscalls). Run it OFF the async worker,
    // bounded: a workspace on a stalled mount would otherwise block `canonicalize()` for
    // minutes and freeze the caller's loop. On timeout → "not in workspace, tool-wide scope",
    // i.e. an ordinary prompt: safe, and never hangs.
    let (in_workspace, scope) = {
        let targets = targets.clone();
        let cwd = cwd.to_path_buf();
        let name = tool_name.to_string();
        let fallback = (false, format!("{name}::"));
        super::run_bounded(super::GATE_FS_TIMEOUT, fallback, move || {
            let in_ws = !targets.is_empty()
                && targets.iter().all(|t| {
                    !t.trim().is_empty()
                        && (path_in_workspace(t, &cwd) || path_in_temp_dir(t, &cwd))
                });
            (in_ws, grant_key(&name, &targets, &cwd))
        })
        .await
    };

    // Entirely in-workspace and non-sensitive → auto-approve. The `!is_empty` + non-blank
    // guards keep an unparseable / empty-path call from vacuously passing.
    if in_workspace {
        return WriteVerdict::Allow("in-workspace write");
    }
    WriteVerdict::Ask {
        grantable: true,
        scope,
    }
}

#[async_trait]
impl ToolMiddleware for WriteApprovalGate {
    async fn before(
        &self,
        call: &mut ToolCall,
        tool: &Arc<dyn Tool>,
        rt: &RequestCtx,
    ) -> BeforeOutcome {
        let name = tool.name();
        // Read + clone in one statement so the lock guard is NOT held across an await —
        // the future must stay Send. A poisoned lock is passed on as "no cwd", which the
        // verdict reads as "relative targets cannot be resolved" (never panic — kernel is
        // panic=abort).
        let cwd = self.cwd.read().ok().map(|g| g.clone());
        let accept_edits = self.accept_edits.load(std::sync::atomic::Ordering::Relaxed);
        match write_verdict(
            &self.sensitive,
            name,
            &call.arguments,
            cwd.as_deref(),
            accept_edits,
        )
        .await
        {
            WriteVerdict::NotOurs => BeforeOutcome::Proceed,
            WriteVerdict::Invalid(why) => BeforeOutcome::deny(why),
            WriteVerdict::Allow(reason) => BeforeOutcome::Allow {
                reason: Some(reason.into()),
            },
            // Sensitive target: asked every time, never remembered.
            WriteVerdict::Ask {
                grantable: false, ..
            } => self.prompt_unremembered(call, tool, rt).await,
            WriteVerdict::Ask { scope, .. } => {
                if self.store.is_granted(&scope) {
                    return BeforeOutcome::Allow {
                        reason: Some("previously granted this session".into()),
                    };
                }
                match self.prompt(call, tool, rt).await {
                    PermissionDecision::AllowOnce => BeforeOutcome::Allow {
                        reason: Some("approved once".into()),
                    },
                    // `AllowAlwaysAll` is the driver's "allow all Bash" option. A write
                    // gate is not bash, so it takes the same tool-wide grant as
                    // `AllowAlways` rather than being refused — the decision variant is
                    // shared across gates, and refusing it here would turn a deliberate
                    // "always" into a silent deny.
                    PermissionDecision::AllowAlways | PermissionDecision::AllowAlwaysAll => {
                        self.store.grant(&scope);
                        BeforeOutcome::Allow {
                            reason: Some("approved always (this folder)".into()),
                        }
                    }
                    PermissionDecision::Deny => {
                        BeforeOutcome::deny(format!("denied by approval policy: {name}"))
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::event::AgentEvent;
    use std::time::Duration;
    use tokio::sync::mpsc::unbounded_channel;

    fn edit_tool() -> Arc<dyn Tool> {
        Arc::new(crate::tools::edit::EditFileTool::default())
    }
    fn write_tool() -> Arc<dyn Tool> {
        Arc::new(crate::tools::write::WriteFileTool::default())
    }

    /// A driver that never answers → the bounded round-trip times out → Null → Deny. So any
    /// path that REACHES the prompt fails closed, and a path that AUTO-APPROVES returns without
    /// touching the (silent) driver.
    fn silent_rt() -> RequestCtx {
        let (tx, _rx) = unbounded_channel::<AgentEvent>();
        RequestCtx::new(tx, Some(Duration::from_millis(20)))
    }

    fn edit_call(path: &str) -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: "edit_file".into(),
            arguments: format!(r#"{{"file_path":{path:?},"old_string":"x","new_string":"y"}}"#),
        }
    }
    fn write_call(path: &str) -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: "write_file".into(),
            arguments: format!(r#"{{"file_path":{path:?},"content":"x"}}"#),
        }
    }

    #[tokio::test]
    async fn non_write_tool_is_not_ours() {
        let gate = WriteApprovalGate::pinned(
            std::env::temp_dir(),
            crate::tools::sensitive_path::test_guard(),
        );
        let tool: Arc<dyn Tool> = Arc::new(crate::tools::read::ReadFileTool::default());
        let mut call = ToolCall {
            id: "1".into(),
            name: "read_file".into(),
            arguments: r#"{"file_path":"a"}"#.into(),
        };
        assert_eq!(
            gate.before(&mut call, &tool, &silent_rt()).await,
            BeforeOutcome::Proceed
        );
    }

    #[tokio::test]
    async fn in_workspace_edit_auto_approves_without_prompt() {
        let ws = tempfile::tempdir().unwrap();
        std::fs::write(ws.path().join("a.rs"), "x").unwrap();
        let gate = WriteApprovalGate::pinned(
            ws.path().to_path_buf(),
            crate::tools::sensitive_path::test_guard(),
        );
        let tool = edit_tool();
        // Relative path inside the workspace → Allow, and the silent driver is never consulted.
        let mut call = edit_call("a.rs");
        let out = gate.before(&mut call, &tool, &silent_rt()).await;
        assert!(
            matches!(out, BeforeOutcome::Allow { .. }),
            "in-workspace edit must auto-approve, got {out:?}"
        );
    }

    #[tokio::test]
    async fn in_workspace_new_file_write_auto_approves() {
        // write_file creating a brand-new file under the workspace: target does not exist yet, so
        // classification must fall back to the deepest existing ancestor (the workspace dir).
        let ws = tempfile::tempdir().unwrap();
        let gate = WriteApprovalGate::pinned(
            ws.path().to_path_buf(),
            crate::tools::sensitive_path::test_guard(),
        );
        let tool = write_tool();
        let mut call = write_call("brand/new/file.txt");
        let out = gate.before(&mut call, &tool, &silent_rt()).await;
        assert!(
            matches!(out, BeforeOutcome::Allow { .. }),
            "new in-workspace file must auto-approve, got {out:?}"
        );
    }

    #[tokio::test]
    async fn out_of_workspace_edit_prompts() {
        let ws = tempfile::tempdir().unwrap();
        // Use a fabricated non-temp, non-workspace absolute path (need not exist — the gate
        // canonicalizes ancestors, eventually reaching `/` which is not temp).
        let target = std::path::PathBuf::from("/atomcode-test-outside-write/x.rs");
        let gate = WriteApprovalGate::pinned(
            ws.path().to_path_buf(),
            crate::tools::sensitive_path::test_guard(),
        );
        let tool = edit_tool();
        let mut call = edit_call(target.to_str().unwrap());
        // Reaches the prompt → silent driver → fails closed.
        let out = gate.before(&mut call, &tool, &silent_rt()).await;
        assert!(
            out.is_deny(),
            "out-of-workspace edit must prompt (fail closed when silent), got {out:?}"
        );
    }

    #[tokio::test]
    async fn sensitive_in_workspace_write_always_prompts() {
        // A `.env` INSIDE the workspace is sensitive → must still prompt (never auto-approved).
        let ws = tempfile::tempdir().unwrap();
        std::fs::write(ws.path().join(".env"), "S=1").unwrap();
        let gate = WriteApprovalGate::pinned(
            ws.path().to_path_buf(),
            crate::tools::sensitive_path::test_guard(),
        );
        let tool = write_tool();
        let mut call = write_call(ws.path().join(".env").to_str().unwrap());
        let out = gate.before(&mut call, &tool, &silent_rt()).await;
        assert!(
            out.is_deny(),
            "sensitive in-workspace write must prompt (fail closed), got {out:?}"
        );
        assert!(out.deny_reason().unwrap().contains("sensitive"));
    }

    #[tokio::test]
    async fn out_of_workspace_grant_is_per_directory() {
        // Pre-grant ONE out-of-workspace DIRECTORY; any file in that folder (incl. a
        // sibling never itself granted, and via the OTHER write tool) auto-approves,
        // while a file in a DIFFERENT folder still prompts. Proves "Always" is
        // per-folder (codex grant_root style) — not per-file, not tool-wide.
        // Uses fabricated non-temp absolute paths (need not exist — grant key is canonical dir).
        let ws = tempfile::tempdir().unwrap();
        let dir_a = std::path::PathBuf::from("/atomcode-test-outside-write-grant/a");
        let dir_b = std::path::PathBuf::from("/atomcode-test-outside-write-grant/b");
        let granted = dir_a.join("granted.rs");
        let sibling = dir_a.join("sibling.rs");
        let other = dir_b.join("other.rs");

        let store: Arc<dyn PermissionStore> = Arc::new(InMemoryPermissionStore::new());
        // Grant is keyed by the folder, from the `granted` file's target.
        store.grant(&format!(
            "writedir::{}",
            canonical_dir_key(granted.to_str().unwrap(), ws.path())
        ));
        let gate = WriteApprovalGate::with_store(
            Arc::new(RwLock::new(ws.path().to_path_buf())),
            store,
            crate::tools::sensitive_path::test_guard(),
        );

        // A sibling in the SAME folder auto-approves — via edit_file...
        let edit = edit_tool();
        let mut s = edit_call(sibling.to_str().unwrap());
        assert!(
            matches!(
                gate.before(&mut s, &edit, &silent_rt()).await,
                BeforeOutcome::Allow { .. }
            ),
            "a sibling in the granted folder must auto-approve (edit_file)"
        );
        // ...and via write_file (proves the grant is cross-tool, not per-tool).
        let write = write_tool();
        let mut w = write_call(dir_a.join("fresh.rs").to_str().unwrap());
        assert!(
            matches!(
                gate.before(&mut w, &write, &silent_rt()).await,
                BeforeOutcome::Allow { .. }
            ),
            "a new file in the granted folder must auto-approve (write_file)"
        );
        // A file in a DIFFERENT folder still prompts.
        let mut o = edit_call(other.to_str().unwrap());
        assert!(
            gate.before(&mut o, &edit, &silent_rt()).await.is_deny(),
            "a file in a different folder must still prompt"
        );
    }

    #[cfg(unix)]
    #[test]
    fn grant_key_is_stable_when_the_target_folder_gets_created() {
        // The reported bug: "本会话总是允许写入此目录" kept asking. The model
        // creates a NEW folder outside the workspace and writes several files
        // into it; the first write keyed the grant on the folder BEFORE it
        // existed, later writes keyed it AFTER — and a plain
        // `canonicalize().unwrap_or` flips between the lexical and the canonical
        // spelling once the folder exists, so the grant never matched again.
        //
        // A symlinked ancestor makes lexical ≠ canonical, so this test genuinely
        // exercises the flip (without one, a temp root already canonicalizes to
        // itself and the bug is invisible).
        let tmp = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(tmp.path()).unwrap().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = std::fs::canonicalize(tmp.path()).unwrap().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        // Targets addressed THROUGH the symlink, in a folder that does not exist yet.
        let newdir_via_link = link.join("report");
        let first = newdir_via_link.join("a.md");
        let second = newdir_via_link.join("b.md");
        let canonical_newdir = real.join("report");

        // Before the folder exists.
        let key_absent = canonical_dir_key(first.to_str().unwrap(), tmp.path());
        // The write tool creates the folder; a later write sees it existing.
        std::fs::create_dir_all(&newdir_via_link).unwrap();
        let key_present_same = canonical_dir_key(first.to_str().unwrap(), tmp.path());
        let key_present_sibling = canonical_dir_key(second.to_str().unwrap(), tmp.path());

        assert_eq!(
            key_absent, key_present_same,
            "the folder key must not change once the folder is created"
        );
        assert_eq!(
            key_absent, key_present_sibling,
            "a sibling in the same folder shares the key across creation"
        );
        // Always the symlink-resolved folder — the same string a pre-existing
        // folder addressed either way would produce.
        assert_eq!(key_present_sibling, canonical_newdir.to_string_lossy());
    }

    #[tokio::test]
    async fn accept_edits_auto_approves_nonsensitive_but_not_sensitive() {
        // accept-edits mode: a non-sensitive out-of-workspace edit auto-approves with
        // NO prompt; a sensitive path still prompts every time (never auto-accepted).
        // Uses fabricated non-temp absolute paths so temp-whitelist doesn't fire.
        let ws = tempfile::tempdir().unwrap();
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(true)); // accept-edits ON
        let gate = WriteApprovalGate::new(
            Arc::new(RwLock::new(ws.path().to_path_buf())),
            crate::tools::sensitive_path::test_guard(),
        )
        .with_accept_edits(flag.clone());
        let tool = write_tool();

        // Non-sensitive out-of-workspace file (not in temp): normally prompts; with accept-edits → Allow.
        let ordinary = std::path::PathBuf::from("/atomcode-test-outside-accept-edits/report.md");
        let mut c = write_call(ordinary.to_str().unwrap());
        assert!(
            matches!(
                gate.before(&mut c, &tool, &silent_rt()).await,
                BeforeOutcome::Allow { .. }
            ),
            "accept-edits must auto-approve a non-sensitive edit"
        );

        // Sensitive path: accept-edits does NOT apply — silent_rt denies the prompt.
        // Use a fabricated path; sensitivity is by name, not existence.
        let secret = std::path::PathBuf::from("/atomcode-test-outside-accept-edits/id_rsa");
        let mut s = write_call(secret.to_str().unwrap());
        assert!(
            gate.before(&mut s, &tool, &silent_rt()).await.is_deny(),
            "accept-edits must NOT auto-approve a sensitive path (still prompts)"
        );

        // Flag off → back to normal prompting for the ordinary out-of-workspace file.
        flag.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut c2 = write_call(ordinary.to_str().unwrap());
        assert!(
            gate.before(&mut c2, &tool, &silent_rt()).await.is_deny(),
            "with accept-edits off, a non-sensitive out-of-workspace edit prompts again"
        );
    }

    #[tokio::test]
    async fn relative_ssh_write_in_home_workspace_still_prompts() {
        // The HIGH fail-open the adversarial review found: a RELATIVE `.ssh/authorized_keys`
        // (no leading slash) that resolves to the real ~/.ssh must NOT auto-approve even though
        // it is "in workspace" when the workspace IS the home dir. Classify on the resolved path.
        // Resolve the real home the same way the gate does; skip if absent in this env.
        #[cfg(windows)]
        let home_var = std::env::var_os("USERPROFILE");
        #[cfg(not(windows))]
        let home_var = std::env::var_os("HOME");
        let Some(home) = home_var
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
        else {
            return;
        };
        // Workspace == home dir; relative ".ssh/authorized_keys" resolves to ~/.ssh/authorized_keys.
        let gate =
            WriteApprovalGate::pinned(home.clone(), crate::tools::sensitive_path::test_guard());
        let tool = write_tool();
        let mut call = write_call(".ssh/authorized_keys");
        let out = gate.before(&mut call, &tool, &silent_rt()).await;
        assert!(
            out.is_deny(),
            "relative ~/.ssh write must prompt (fail closed), got {out:?}"
        );
        assert!(out.deny_reason().unwrap().contains("sensitive"));
    }

    #[tokio::test]
    async fn system_prefix_write_prompts_and_is_not_remembered() {
        // /etc is system-protected → sensitive → prompt every time (Issue 2 / v1 parity).
        let ws = tempfile::tempdir().unwrap();
        let gate = WriteApprovalGate::pinned(
            ws.path().to_path_buf(),
            crate::tools::sensitive_path::test_guard(),
        );
        let tool = write_tool();
        #[cfg(not(target_os = "windows"))]
        let target = "/etc/cron.d/x";
        #[cfg(target_os = "windows")]
        let target = r"C:\Windows\System32\drivers\etc\hosts";
        let mut call = write_call(target);
        let out = gate.before(&mut call, &tool, &silent_rt()).await;
        assert!(
            out.is_deny(),
            "system-protected write must prompt (fail closed), got {out:?}"
        );
    }

    #[tokio::test]
    async fn blank_file_path_does_not_auto_approve() {
        // Issue 3: an empty file_path must not vacuously auto-approve via the in-workspace shortcut.
        let ws = tempfile::tempdir().unwrap();
        let gate = WriteApprovalGate::pinned(
            ws.path().to_path_buf(),
            crate::tools::sensitive_path::test_guard(),
        );
        let tool = write_tool();
        let mut call = write_call("");
        let out = gate.before(&mut call, &tool, &silent_rt()).await;
        assert!(
            out.is_deny(),
            "blank path must prompt (fail closed), not auto-approve, got {out:?}"
        );
    }

    #[test]
    fn path_is_sensitive_matches_v1_set() {
        let guard = crate::tools::sensitive_path::test_guard();
        let path_is_sensitive = |p: &Path| guard.path_is_sensitive(p);
        use std::path::Path;
        // secret filename / extension (unconditional)
        assert!(path_is_sensitive(Path::new("/anywhere/id_rsa")));
        assert!(path_is_sensitive(Path::new("/proj/.env")));
        assert!(path_is_sensitive(Path::new("/proj/server.pem")));
        assert!(path_is_sensitive(Path::new("/proj/tls.key")));
        // system-protected prefix (with exceptions honored)
        #[cfg(not(target_os = "windows"))]
        {
            assert!(path_is_sensitive(Path::new("/etc/hosts")));
            assert!(path_is_sensitive(Path::new("/usr/lib/x")));
            assert!(
                !path_is_sensitive(Path::new("/usr/local/bin/x")),
                "exception"
            );
            assert!(
                !path_is_sensitive(Path::new("/var/folders/ab/x")),
                "tmp exception"
            );
        }
        // ordinary project files are not sensitive
        assert!(!path_is_sensitive(Path::new("/proj/src/main.rs")));
        assert!(!path_is_sensitive(Path::new("/proj/README.md")));
    }

    #[tokio::test]
    async fn sensitive_write_never_consults_the_grant_cache() {
        // Even if a path key for the sensitive file is somehow present, a sensitive write must
        // re-prompt every time (it is never path-remembered).
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("id_rsa");
        std::fs::write(&secret, "k").unwrap();
        let store: Arc<dyn PermissionStore> = Arc::new(InMemoryPermissionStore::new());
        store.grant(&format!(
            "writedir::{}",
            canonical_dir_key(secret.to_str().unwrap(), ws.path())
        ));
        let gate = WriteApprovalGate::with_store(
            Arc::new(RwLock::new(ws.path().to_path_buf())),
            store,
            crate::tools::sensitive_path::test_guard(),
        );
        let tool = edit_tool();
        let mut call = edit_call(secret.to_str().unwrap());
        let out = gate.before(&mut call, &tool, &silent_rt()).await;
        assert!(
            out.is_deny(),
            "sensitive write must ignore the cache and prompt (fail closed), got {out:?}"
        );
    }

    #[test]
    fn path_in_workspace_classifies_paths() {
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path();
        std::fs::write(root.join("a.rs"), "x").unwrap();
        // existing in-workspace file, relative + absolute
        assert!(path_in_workspace("a.rs", root));
        assert!(path_in_workspace(root.join("a.rs").to_str().unwrap(), root));
        // not-yet-created file under the workspace
        assert!(path_in_workspace("sub/new.rs", root));
        // `..` escape and an absolute outside path
        assert!(!path_in_workspace("../escape.rs", root));
        let outside = tempfile::tempdir().unwrap();
        assert!(!path_in_workspace(
            outside.path().join("x.rs").to_str().unwrap(),
            root
        ));
    }

    #[test]
    fn write_targets_extracts_per_tool() {
        assert_eq!(
            write_targets(
                "edit_file",
                r#"{"file_path":"a.rs","old_string":"x","new_string":"y"}"#
            ),
            vec!["a.rs".to_string()]
        );
        assert_eq!(
            write_targets("write_file", r#"{"file_path":"b.rs","content":"x"}"#),
            vec!["b.rs".to_string()]
        );
        // search_replace default root = "."
        assert_eq!(
            write_targets("search_replace", r#"{"search":"a","replace":"b"}"#),
            vec![".".to_string()]
        );
        assert_eq!(
            write_targets(
                "parallel_edit_files",
                r#"{"files":[{"path":"x","instruction":"i"},{"path":"y","instruction":"j"}]}"#
            ),
            vec!["x".to_string(), "y".to_string()]
        );
        assert!(write_targets("edit_file", "not json").is_empty());
        assert!(write_targets("bash", r#"{"command":"ls"}"#).is_empty());
    }

    /// A call that names no file has nothing to approve: it is refused with the reason, in
    /// any edit mode, and every call the tools do take is still judged by its path.
    #[tokio::test]
    async fn a_call_without_a_path_is_refused_and_not_asked_about() {
        let ws = tempfile::tempdir().unwrap();
        let guard = crate::tools::sensitive_path::test_guard();
        for (tool, args, why) in [
            (
                "write_file",
                r#"{"content":"x"}"#,
                "missing field `file_path`",
            ),
            (
                "write_file",
                r#"{"file_path":" ","content":"x"}"#,
                "`file_path` is empty",
            ),
            ("edit_file", r#"{"file_path":null}"#, "expected a string"),
            ("edit_file", "not json", "invalid arguments"),
            (
                "parallel_edit_files",
                r#"{"files":[{"instruction":"i"}]}"#,
                "missing field `path`",
            ),
            ("search_replace", r#"{"path":3}"#, "expected a string"),
        ] {
            for accept_edits in [false, true] {
                match write_verdict(&guard, tool, args, Some(ws.path()), accept_edits).await {
                    WriteVerdict::Invalid(text) => {
                        assert!(
                            text.contains(why) && text.starts_with(tool),
                            "{tool}: {text}"
                        )
                    }
                    other => panic!("{tool} {args}: {other:?}"),
                }
            }
        }
        for (tool, args) in [
            ("write_file", r#"{"file_path":"/srv/a"}"#),
            (
                "search_replace",
                r#"{"path":"/srv","search":"a","replace":"b"}"#,
            ),
            ("parallel_edit_files", r#"{"files":[{"path":"/srv/a"}]}"#),
            ("apply_patch", r#"{"patch":"?"}"#),
        ] {
            let verdict = write_verdict(&guard, tool, args, Some(ws.path()), false).await;
            assert!(
                matches!(verdict, WriteVerdict::Ask { .. }),
                "{tool}: {verdict:?}"
            );
        }
    }
}
