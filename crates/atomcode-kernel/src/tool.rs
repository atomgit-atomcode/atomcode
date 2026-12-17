//! Tools mounted into the kernel — and the kernel's **trust-model contract**.
//!
//! # Trust model (read before mounting a tool)
//!
//! The kernel is a neutral, embeddable SDK. It does **NOT sandbox** the tools it
//! hosts. MOUNTING a tool GRANTS its `execute` the host process's **full ambient
//! authority** — the same environment variables, filesystem, network, and
//! secrets the host process itself holds. There is no privilege boundary between
//! a mounted tool and the embedder.
//!
//! * [`RiskLevel`] is **advisory metadata only**. A tool declares it; a
//!   specialization's approval middleware MAY read it to decide whether to gate a
//!   call. It is NOT an enforcement boundary — the kernel never blocks, drops, or
//!   confines a call based on its `RiskLevel`. Rating a call `Safe` confines
//!   nothing; rating it `Risky` stops nothing on its own.
//! * The kernel's ONE built-in safety mechanism at this altitude is the
//!   **tool-result size cap** (`agent::AgentBuilder::max_tool_result_bytes`,
//!   default 64 KiB): it bounds how many bytes a tool result can inject into the
//!   context window / host memory. That is the limit of what the kernel can own
//!   here.
//! * **OS-level isolation is the EMBEDDER's responsibility**, not the kernel's.
//!   seccomp, namespaces, containers, a separate child process, a restricted
//!   user, network egress controls — these live at the OS / driver / an L1
//!   capability layer. The kernel deliberately does not implement them: doing so
//!   would be out of its altitude (it has no OS-specific knowledge and must stay
//!   portable). An embedder mounting untrusted tools MUST provide isolation
//!   itself.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON arguments string from the model.
    pub arguments: String,
}

use crate::event::PolicyIntervention;
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

/// Risk classification a tool declares about itself. **Advisory metadata, NOT an
/// enforcement boundary** (see the module-level trust-model contract): the kernel
/// only *knows* risk; it does nothing about it — it never blocks, drops, or
/// sandboxes a call based on its `RiskLevel`. "Approval" is a specialization
/// concept built on top (see testkit::ApprovalMiddleware) that MAY read this to
/// decide whether to gate. This boundary keeps approval OUT of the kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskLevel {
    Safe,
    Risky,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolResult {
    pub call_id: String,
    pub content: String,
    pub is_error: bool,
    /// Inline images a tool produced for a VISION model to SEE (e.g. `read_file`
    /// returning a picture instead of the "binary, cannot display" dead-end). A
    /// TRANSIENT carrier on the result, NOT persisted onto the tool-result message:
    /// the agent loop lifts these onto a follow-up `Role::User` message (the only
    /// role a provider serializes images on — OpenAI rejects images in a `tool`
    /// message), exactly mirroring how user-pasted images already reach the model.
    /// Empty for every text tool. ADDITIVE: `#[serde(default)]` so an older snapshot
    /// (no `images`) still deserializes (→ empty). See [`crate::message::ImageContent`].
    #[serde(default)]
    pub images: Vec<crate::message::ImageContent>,
}

/// What the LLM sees for a mounted tool.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// Execution context passed to tools. Deliberately minimal: NO semantic/graph/lsp
/// services — proving the kernel needs none. NOTE the trust model (module doc):
/// the kernel does not sandbox; `execute` runs with the host process's full
/// ambient authority. The only bound the kernel imposes on a tool is the size of
/// the `ToolResult.content` it may inject (`AgentBuilder::max_tool_result_bytes`).
///
/// `cancel` is the per-turn cooperative-cancellation token. A long-running tool
/// SHOULD poll `ctx.cancel.is_cancelled()` or `select!` on `ctx.cancel.cancelled()`
/// to bail out and RELEASE ITS RESOURCES. On cancel the kernel drops the execute
/// future as a backstop, but dropping only STOPS POLLING — it is NOT cleanup: any
/// subprocess / fd / partial write the tool spawned is the TOOL's responsibility
/// to reclaim, via cooperative cancel-polling or an RAII `Drop` guard on the
/// resource (e.g. a child-process handle that SIGKILLs on drop). A tool that does
/// neither may leak on cancel, and a side effect already in flight when the future
/// is dropped is reported to the model as cancelled even though it may have landed.
/// A live progress channel a long-running tool MAY use to report incremental status to
/// the DRIVER mid-execution — e.g. a sub-agent tool reporting per-task progress, or a
/// batch editor reporting per-file. Each [`emit`](ProgressSink::emit) becomes an
/// `AgentEvent::ToolProgress` tagged with the executing call's id. Cheap to clone; the
/// `noop()` sink (the DEFAULT, installed when no driver wires one) silently discards, so
/// a tool can always call `emit` without branching.
///
/// NEUTRALITY: the kernel knows nothing about "sub-agents" (those are an L2 composition
/// — a tool running a child session). This is the GENERIC observability seam such a tool
/// builds on to surface child/sub-task progress; the kernel only forwards the bytes.
#[derive(Clone)]
pub struct ProgressSink {
    inner: Option<Arc<dyn Fn(String) + Send + Sync>>,
    file_edit: Option<Arc<dyn Fn(ToolFileEdit) + Send + Sync>>,
    source_id: Option<Arc<str>>,
}

impl ProgressSink {
    /// A sink that discards (no driver listening). The default.
    pub fn noop() -> Self {
        Self {
            inner: None,
            file_edit: None,
            source_id: None,
        }
    }
    /// A sink backed by `f`. The kernel installs one that forwards to the driver event
    /// stream, tagging each message with the executing call's id.
    pub fn new(f: Arc<dyn Fn(String) + Send + Sync>) -> Self {
        Self {
            inner: Some(f),
            file_edit: None,
            source_id: None,
        }
    }
    /// Build a sink whose generic progress stream is correlated to a stable
    /// source id. The kernel uses the tool call id; composed tools may reuse it
    /// to correlate richer side-channel projections without depending on event
    /// arrival order.
    pub fn with_source_id(
        source_id: impl Into<Arc<str>>,
        f: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        Self {
            inner: Some(f),
            file_edit: None,
            source_id: Some(source_id.into()),
        }
    }
    /// Bind a driver-provided (or silent) progress sink to the actual invocation.
    pub fn for_call(mut self, id: &str) -> Self {
        if self.source_id() != Some(id) {
            self.source_id = Some(id.into());
        }
        self
    }
    pub fn source_id(&self) -> Option<&str> {
        self.source_id.as_deref()
    }
    /// Add a receiver for bounded, confirmed file edits.
    pub fn with_file_edits(mut self, sink: Arc<dyn Fn(ToolFileEdit) + Send + Sync>) -> Self {
        self.file_edit = Some(sink);
        self
    }

    pub fn file_edit_budget(&self, path: &std::path::Path, after: &str) -> Option<usize> {
        // Never truncate to snippets: a consumer can treat these as whole-file text.
        const MAX_BYTES: usize = 32 * 1024;
        if !path.is_absolute() || self.file_edit.is_none() {
            return None;
        }
        MAX_BYTES.checked_sub(after.len())
    }

    pub fn report_file_edit(&self, path: &std::path::Path, before: &str, after: &str) {
        self.report_file_change(path, Some(before), after);
    }

    pub fn report_file_creation(&self, path: &std::path::Path, after: &str) {
        self.report_file_change(path, None, after);
    }

    fn report_file_change(&self, path: &std::path::Path, before: Option<&str>, after: &str) {
        if let Some(sink) = &self.file_edit {
            if self
                .file_edit_budget(path, after)
                .is_some_and(|budget| before.unwrap_or_default().len() <= budget)
                && before != Some(after)
            {
                sink(ToolFileEdit {
                    path: path.to_owned(),
                    before: before.map(str::to_owned),
                    after: after.into(),
                });
            }
        }
    }

    /// Whether a driver is listening.
    pub fn is_active(&self) -> bool {
        self.inner.is_some()
    }

    /// Report incremental progress to the driver. No-op if no driver is listening.
    pub fn emit(&self, message: impl Into<String>) {
        if let Some(f) = &self.inner {
            f(message.into());
        }
    }
}

impl Default for ProgressSink {
    fn default() -> Self {
        Self::noop()
    }
}

impl std::fmt::Debug for ProgressSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressSink")
            .field("active", &self.inner.is_some())
            .field("source_id", &self.source_id)
            .finish()
    }
}

/// Complete text of a file immediately before and after a verified write.
/// Transient presentation data, carried separately from the model result.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolFileEdit {
    pub path: PathBuf,
    /// Absent when the write created the file.
    pub before: Option<String>,
    pub after: String,
}

pub struct ToolContext {
    pub working_dir: PathBuf,
    pub cancel: tokio_util::sync::CancellationToken,
    /// Live progress channel (see [`ProgressSink`]). Default `noop()` — a tool reports
    /// progress only if it wants to, and only a driver that cares receives it.
    pub progress: ProgressSink,
    /// Request seam so a tool can ask the driver a structured question and await the
    /// answer. `None` in tests/headless → `request()` returns Null and callers degrade.
    pub requester: Option<crate::request::Requester>,
}

impl ToolContext {
    pub async fn request(&self, kind: &str, payload: serde_json::Value) -> serde_json::Value {
        match &self.requester {
            Some(r) => r.request(kind, payload).await,
            None => serde_json::Value::Null,
        }
    }
}

/// A mounted tool. Its `execute` runs with the host process's FULL ambient
/// authority — the kernel does not sandbox it (see the module-level trust-model
/// contract). The kernel's only built-in bound on a tool is the size of the
/// result it may return (`agent::AgentBuilder::max_tool_result_bytes`); a tool
/// returning a huge `ToolResult.content` is TRUNCATED to that cap before the
/// model / history / driver see it, so a runaway tool cannot blow the context
/// window. A tool MAY also self-cap, but need not — the kernel cap is a central
/// backstop for third-party tools that do not.
///
/// # PANIC CONTRACT (must-not-panic)
///
/// An `execute` (or any trait method) **MUST NOT panic**. The kernel does **NOT**
/// isolate panics: under the workspace `panic = "abort"` profile a panic ABORTS
/// THE HOST PROCESS (and `catch_unwind` is a no-op there), and under an unwind
/// profile a panicking tool is not currently caught either — so a panicking tool
/// takes down the whole session / process. This is the SAME trust posture as the
/// sandbox contract above: treat all injected code as must-not-panic. A tool that
/// can fail must return `ToolResult { is_error: true, .. }`, never panic.
#[async_trait]
pub trait Tool: Send + Sync + std::any::Any {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters_schema(&self) -> serde_json::Value;
    /// Risk classification for THIS call — arg-aware, so e.g. a bash tool can rate
    /// `rm -rf` Risky and `ls` Safe. Conservative default: Safe. The tool owns this
    /// (intrinsic knowledge of its args); a specialization's approval middleware
    /// reads it to decide whether to gate.
    fn risk(&self, _args: &str) -> RiskLevel {
        RiskLevel::Safe
    }
    /// Whether this tool is KNOWN to be read-only (no side effects) — an intrinsic
    /// property of the tool, distinct from `risk()` (which folds in trust/approval
    /// state). Default `false` (unknown). An MCP tool sets this from the server's
    /// `annotations.readOnlyHint`. A specialization (e.g. plan mode) reads it to allow
    /// read-only external queries that it would otherwise gate — a read-only tool
    /// cannot modify anything, so it is safe during read-only exploration.
    fn read_only_hint(&self) -> bool {
        false
    }
    /// Whether this tool ALREADY bounds and structures its own output, so a result
    /// transformer that truncates oversized output (e.g. the artifact head/tail
    /// middleware) must pass it through WHOLE. A tool returns `true` to promise its
    /// result is self-capped and carries structure that generic truncation would
    /// destroy — e.g. `read_file` caps itself at its own byte budget and its 1-based
    /// line numbering + pagination must survive intact. Default `false` (generic
    /// truncation applies). This is the tool-side contract that lets the middleware
    /// stay generic instead of hardcoding a per-tool exemption list.
    fn self_bounds_output(&self) -> bool {
        false
    }
    /// Whether THIS call (with these args) may run CONCURRENTLY with other tools in
    /// the same assistant message. Arg-aware: a tool's safety can depend on its
    /// arguments — `bash` is parallel-safe only for provably read-only commands, so
    /// it inspects `_args`. Arg-independent tools ignore `_args` and defer to
    /// `read_only_hint()` (the single "no side effects" property, also read by plan
    /// mode). A side-effecting tool leaves this `false` and is serialized behind the
    /// write-lock by the executor.
    fn parallel_safe(&self, _args: &str) -> bool {
        self.read_only_hint()
    }
    /// The scope under which an "always" approval grant ("总是 / Always") is
    /// remembered for THIS call. Two calls that yield the SAME scope string share a
    /// single grant — approving "always" on one auto-approves the other for the
    /// session. The conservative DEFAULT is the exact `args`, so each distinct call
    /// is remembered on its own; this is correct for a tool like `bash`, where every
    /// destructive command must be approved individually (approving `rm -rf foo`
    /// must NOT blanket-approve `rm -rf bar`). A tool whose calls always differ in
    /// args but whose approval is meaningfully tool-wide (`edit_file`, `write_file`,
    /// …) overrides this to a constant so "Always" covers ALL its future calls this
    /// session — matching v1's tool-wide `grant_session(&call.name)`. Advisory
    /// metadata only: a specialization's approval middleware reads it; the kernel
    /// itself never gates.
    fn always_grant_scope(&self, args: &str) -> String {
        args.to_string()
    }
    /// The "allow all of THIS group this session" family this call belongs to, if
    /// the person may grant a session-wide blanket for it — `Some("bash")` for an
    /// ordinary shell command, so an approval panel can offer "本会话允许所有 Bash"
    /// and a later command in the same group runs without asking. `None` (the
    /// default) means no such blanket is offered: a call whose target is SENSITIVE
    /// (credentials, `~/.ssh`, `.env`) returns `None` even for a group that
    /// otherwise supports it, so the blanket can never cover it — the floor that
    /// keeps "allow all" from meaning "allow the one thing that must always ask".
    /// Advisory only: a specialization's approval policy reads it; the kernel never
    /// gates.
    fn allow_all_group(&self, _args: &str) -> Option<String> {
        None
    }
    /// Lift a policy intervention discovered behind this tool's execution
    /// boundary (for example, a task tool whose child agent hit a hard policy
    /// gate). Implementations may sanitize `result` before it is observed by
    /// middleware, the driver, history, or the model. The conservative default
    /// is no intervention.
    fn take_policy_intervention(&self, _result: &mut ToolResult) -> Option<PolicyIntervention> {
        None
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult;
}

/// Coerce argument strings into the types a tool's schema declares, before the
/// arguments reach the tool's own `serde_json::from_str` (or equivalent).
///
/// Models occasionally quote scalar values the schema declares as a number or
/// boolean — `"limit": "100"`, `"force": "true"`. The strict parse inside the
/// tool then rejects the whole call for a typo a reader resolves without
/// thinking. The schema is the tool's own declaration of what it accepts, so a
/// value that arrives as a string but is DECLARED `integer`, `number` or
/// `boolean` and parses as one is converted; anything else passes through
/// untouched. Passing through is byte-for-byte only while NO field is coerced:
/// once any field is coerced the whole object is re-serialized (`Value`'s
/// canonical form — key order and numeric/escape normalization follow the
/// active `serde_json` map implementation), so the string a tool receives may
/// differ textually from `call.arguments` while meaning the same. A field the
/// schema declares as a string is never touched, malformed JSON is never
/// touched, and an unparsable value keeps failing the tool's own validation —
/// the coercion can only narrow the error surface, never widen what a tool
/// accepts.
/// The coercion target a schema `type` declaration resolves to, if any. JSON
/// Schema allows `type` to be a string OR an array of strings; the array form
/// (`["integer","null"]` — an optional numeric field) is common, so a single
/// string match would skip every optional field. Returns the FIRST coercible
/// member (`integer`/`number`/`boolean`) in declaration order; `null` and any
/// other member are ignored (a string value is never coerced to `null`).
fn coerce_target(declared: &serde_json::Value) -> Option<&'static str> {
    let coercible = |t: &str| matches!(t, "integer" | "number" | "boolean");
    match declared.get("type")? {
        serde_json::Value::String(t) if coercible(t) => Some(match t.as_str() {
            "integer" => "integer",
            "number" => "number",
            "boolean" => "boolean",
            _ => return None,
        }),
        serde_json::Value::Array(items) => {
            // A union that ALSO permits `string` (`["integer","string"]`) is left
            // untouched: the schema explicitly allows the string value, so
            // coercing `"100"` to `100` rewrites a value the tool accepts as-is —
            // the coercion may only fix a value the schema would REJECT as a
            // string, never one it accepts. Only a union WITHOUT `string`
            // (`["integer","null"]`, an optional numeric) is safe to coerce.
            if items.iter().any(|item| item.as_str() == Some("string")) {
                return None;
            }
            items.iter().find_map(|item| {
                item.as_str()
                    .filter(|t| coercible(t))
                    .map(|t| match t {
                        "integer" => "integer",
                        "number" => "number",
                        "boolean" => "boolean",
                        _ => unreachable!("filtered by coercible"),
                    })
            })
        }
        _ => None,
    }
}

/// Models occasionally quote scalar values the schema declares as a number or
/// boolean — `"limit": "100"`, `"force": "true"`. The strict parse inside the
/// tool then rejects the whole call for a typo a reader resolves without
/// thinking. The schema is the tool's own declaration of what it accepts, so a
/// value that arrives as a string but is DECLARED `integer`, `number` or
/// `boolean` (and whose declaration does not also permit `string`) and parses
/// as one is converted; anything else passes through untouched. Passing through
/// is byte-for-byte only while NO field is coerced: once any field is coerced
/// the whole object is re-serialized (`Value`'s canonical form — key order and
/// numeric/escape normalization follow the active `serde_json` map
/// implementation), so the string a tool receives may differ textually from
/// `call.arguments` while meaning the same. A field the schema declares as a
/// string (or permits `string` in a union) is never touched, malformed JSON is
/// never touched, and an unparsable value keeps failing the tool's own
/// validation — the coercion can only narrow the error surface, never widen
/// what a tool accepts.
pub fn coerce_tool_arguments<'a>(arguments: &'a str, schema: &serde_json::Value) -> std::borrow::Cow<'a, str> {
    // Defense-in-depth bound, matching `repair_tool_args`: a multi-hundred-KB
    // argument is either already-valid (the tool parses it directly) or
    // hopeless — don't run a full DOM parse over a giant blob. Caps the work
    // and allocation on pathological input.
    const MAX_COERCE_BYTES: usize = 512 * 1024;
    if arguments.len() > MAX_COERCE_BYTES {
        return std::borrow::Cow::Borrowed(arguments);
    }
    // Cheap pre-check before the full parse: a schema with no coercible
    // property (no `integer`/`number`/`boolean` declaration) can never change
    // the arguments, so the hot path skips parsing entirely. The schema is the
    // tool's own declaration, so this is exact, not a heuristic.
    let Some(properties) = schema.get("properties").and_then(|p| p.as_object()) else {
        return std::borrow::Cow::Borrowed(arguments);
    };
    if !properties.values().any(|declared| coerce_target(declared).is_some()) {
        return std::borrow::Cow::Borrowed(arguments);
    }
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return std::borrow::Cow::Borrowed(arguments);
    };
    let Some(object) = value.as_object_mut() else {
        return std::borrow::Cow::Borrowed(arguments);
    };
    let mut changed = false;
    for (key, declared) in properties {
        // `coerce_target` resolves both the string and the array form of the
        // `type` declaration — an optional numeric field (`["integer","null"]`)
        // is a common schema shape and must not be skipped.
        let Some(declared_type) = coerce_target(declared) else {
            continue;
        };
        let Some(slot) = object.get_mut(key.as_str()) else {
            continue;
        };
        let serde_json::Value::String(raw) = slot else {
            continue;
        };
        let coerced = match declared_type {
            "integer" => raw
                .parse::<i64>()
                .ok()
                .map(serde_json::Number::from)
                .or_else(|| raw.parse::<u64>().ok().map(serde_json::Number::from))
                .map(serde_json::Value::Number),
            "number" => raw
                // Preserve integer precision: a `number`-declared field holding a
                // large integer (beyond f64's 2^53 exact range) must not lose
                // digits through f64. Try the exact integer forms first (as the
                // `integer` branch does), then fall back to f64 for genuine
                // floats.
                .parse::<i64>()
                .ok()
                .map(serde_json::Number::from)
                .or_else(|| raw.parse::<u64>().ok().map(serde_json::Number::from))
                .or_else(|| {
                    raw.parse::<f64>()
                        .ok()
                        .and_then(serde_json::Number::from_f64)
                })
                .map(serde_json::Value::Number),
            "boolean" => match raw.as_str() {
                "true" => Some(serde_json::Value::Bool(true)),
                "false" => Some(serde_json::Value::Bool(false)),
                _ => None,
            },
            _ => None,
        };
        if let Some(coerced) = coerced {
            // `slot` is a string here and `coerced` never is, so a comparison
            // would always report a change — assign directly.
            *slot = coerced;
            changed = true;
        }
    }
    if changed {
        std::borrow::Cow::Owned(value.to_string())
    } else {
        std::borrow::Cow::Borrowed(arguments)
    }
}

/// Holds *all* available tools. Clones share the same registry so a runtime-owned
/// background capability reconciler can register tools before publishing a new
/// mounted snapshot. BTreeMap preserves deterministic prompt ordering.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: Arc<RwLock<BTreeMap<String, Arc<dyn Tool>>>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let mut tools = match self.tools.write() {
            Ok(tools) => tools,
            Err(poisoned) => poisoned.into_inner(),
        };
        tools.insert(tool.name().to_string(), tool);
    }
    /// Select the subset exposed to the LLM. Unmounted tools never produce a
    /// ToolDef and are not resolvable during a turn → zero effect on the agent.
    pub fn mount(&self, names: &[&str]) -> MountedTools {
        let (mounted, _publisher) = self.mount_updatable(names);
        mounted
    }

    /// Select a subset whose complete contents may later be atomically replaced.
    ///
    /// The publisher is deliberately separate from [`MountedTools`]: the agent
    /// only reads snapshots, while the embedding runtime remains the sole writer.
    pub fn mount_updatable(&self, names: &[&str]) -> (MountedTools, MountedToolsPublisher) {
        let snapshot = Arc::new(MountedToolsSnapshot::new(
            ToolCatalogRevision(0),
            self.select(names),
        ));
        let current = Arc::new(RwLock::new(snapshot));
        (
            MountedTools {
                current: current.clone(),
            },
            MountedToolsPublisher { current },
        )
    }

    fn select(&self, names: &[&str]) -> BTreeMap<String, Arc<dyn Tool>> {
        let tools = match self.tools.read() {
            Ok(tools) => tools,
            Err(poisoned) => poisoned.into_inner(),
        };
        names
            .iter()
            .filter_map(|n| tools.get(*n).map(|t| (n.to_string(), t.clone())))
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct ToolCatalogRevision(pub u64);

#[derive(Clone)]
pub struct MountedTools {
    current: Arc<RwLock<Arc<MountedToolsSnapshot>>>,
}

/// The exact tool definitions and implementations used for one agent turn.
///
/// A snapshot stays valid after a newer catalog is published, preventing a
/// model request and its subsequent tool execution from observing different
/// tool sets.
pub struct MountedToolsSnapshot {
    revision: ToolCatalogRevision,
    selected: BTreeMap<String, Arc<dyn Tool>>,
    defs: Arc<[ToolDef]>,
}

impl MountedToolsSnapshot {
    fn new(revision: ToolCatalogRevision, selected: BTreeMap<String, Arc<dyn Tool>>) -> Self {
        let defs = selected
            .values()
            .map(|t| ToolDef {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.parameters_schema(),
            })
            .collect::<Vec<_>>()
            .into();
        Self {
            revision,
            selected,
            defs,
        }
    }

    pub fn revision(&self) -> ToolCatalogRevision {
        self.revision
    }

    pub fn defs(&self) -> Vec<ToolDef> {
        self.defs.to_vec()
    }

    /// Share this immutable catalog without cloning tool names, descriptions or schemas.
    pub fn defs_arc(&self) -> Arc<[ToolDef]> {
        Arc::clone(&self.defs)
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.selected.get(name).cloned()
    }
}

/// Runtime-owned write side of an updatable tool mount.
///
/// Publishing always replaces the full selected set under one write lock. Clones
/// are writer capabilities for tasks spawned by that same runtime owner; revision
/// assignment remains serialized by the shared lock.
#[derive(Clone)]
pub struct MountedToolsPublisher {
    current: Arc<RwLock<Arc<MountedToolsSnapshot>>>,
}

impl MountedToolsPublisher {
    pub fn publish(&self, registry: &ToolRegistry, names: &[&str]) -> ToolCatalogRevision {
        let selected = registry.select(names);
        let mut current = match self.current.write() {
            Ok(current) => current,
            Err(poisoned) => poisoned.into_inner(),
        };
        let revision = ToolCatalogRevision(current.revision.0.saturating_add(1));
        *current = Arc::new(MountedToolsSnapshot::new(revision, selected));
        revision
    }
}

impl MountedTools {
    pub fn snapshot(&self) -> Arc<MountedToolsSnapshot> {
        match self.current.read() {
            Ok(current) => current.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub fn defs(&self) -> Vec<ToolDef> {
        self.snapshot().defs()
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.snapshot().get(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Arc;

    #[test]
    fn parallel_safe_defaults_to_read_only_hint() {
        struct Plain;
        #[async_trait::async_trait]
        impl Tool for Plain {
            fn name(&self) -> &str {
                "plain"
            }
            fn description(&self) -> &str {
                ""
            }
            fn parameters_schema(&self) -> serde_json::Value {
                serde_json::json!({})
            }
            async fn execute(&self, _a: &str, _c: &ToolContext) -> ToolResult {
                ToolResult {
                    call_id: String::new(),
                    content: String::new(),
                    is_error: false,
                    images: vec![],
                }
            }
        }
        struct RO;
        #[async_trait::async_trait]
        impl Tool for RO {
            fn name(&self) -> &str {
                "ro"
            }
            fn description(&self) -> &str {
                ""
            }
            fn parameters_schema(&self) -> serde_json::Value {
                serde_json::json!({})
            }
            fn read_only_hint(&self) -> bool {
                true
            }
            async fn execute(&self, _a: &str, _c: &ToolContext) -> ToolResult {
                ToolResult {
                    call_id: String::new(),
                    content: String::new(),
                    is_error: false,
                    images: vec![],
                }
            }
        }
        assert!(
            !Plain.parallel_safe("{}"),
            "default (no read_only_hint) is NOT parallel-safe"
        );
        assert!(RO.parallel_safe("{}"), "a read-only tool IS parallel-safe");
    }

    struct Dummy(&'static str, RiskLevel);

    #[async_trait]
    impl Tool for Dummy {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "dummy"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        fn risk(&self, _args: &str) -> RiskLevel {
            self.1
        }
        async fn execute(&self, _args: &str, _ctx: &ToolContext) -> ToolResult {
            ToolResult {
                call_id: String::new(),
                content: "ok".into(),
                is_error: false,
                images: vec![],
            }
        }
    }

    #[test]
    fn progress_noop_sink_is_silent() {
        ProgressSink::noop().emit("ignored"); // no listener → must not panic
        ProgressSink::default().emit("also ignored");
    }

    #[test]
    fn progress_sink_exposes_optional_source_identity() {
        let sink = ProgressSink::with_source_id("call-7", Arc::new(|_| {}));
        assert_eq!(sink.source_id(), Some("call-7"));
        assert_eq!(sink.for_call("actual").source_id(), Some("actual"));
        assert_eq!(
            ProgressSink::noop().for_call("silent").source_id(),
            Some("silent")
        );
        assert_eq!(ProgressSink::new(Arc::new(|_| {})).source_id(), None);
        assert_eq!(ProgressSink::noop().source_id(), None);
    }

    #[test]
    fn progress_sink_forwards_each_message() {
        use std::sync::Mutex;
        let captured = Arc::new(Mutex::new(Vec::new()));
        let c2 = captured.clone();
        let sink = ProgressSink::new(Arc::new(move |m| c2.lock().unwrap().push(m)));
        sink.emit("a");
        sink.emit("b");
        assert_eq!(
            *captured.lock().unwrap(),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn shared_definitions_keep_snapshot_identity_after_publication() {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(Dummy("echo", RiskLevel::Safe)));
        registry.register(Arc::new(Dummy("write", RiskLevel::Risky)));
        let (mounted, publisher) = registry.mount_updatable(&["echo"]);
        let first = mounted.snapshot();
        let shared = first.defs_arc();
        assert!(Arc::ptr_eq(&shared, &first.defs_arc()));
        let mut owned = first.defs();
        owned[0].name.clear();
        assert_eq!(shared[0].name, "echo");
        publisher.publish(&registry, &["write"]);
        let second = mounted.snapshot().defs_arc();
        assert_eq!(shared[0].name, "echo");
        assert_eq!(second[0].name, "write");
        assert!(!Arc::ptr_eq(&shared, &second));
    }

    #[test]
    fn only_mounted_tools_are_exposed_or_resolvable() {
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(Dummy("echo", RiskLevel::Safe)));
        reg.register(Arc::new(Dummy("risky_write", RiskLevel::Risky)));

        let mounted = reg.mount(&["echo"]);

        let defs = mounted.defs();
        assert_eq!(defs.len(), 1, "unmounted tool must not appear in ToolDefs");
        assert_eq!(defs[0].name, "echo");

        assert!(mounted.get("echo").is_some());
        assert!(
            mounted.get("risky_write").is_none(),
            "unmounted tool must be inert/invisible"
        );
    }

    #[test]
    fn updatable_mount_publishes_an_atomic_new_snapshot() {
        let mut initial = ToolRegistry::new();
        initial.register(Arc::new(Dummy("echo", RiskLevel::Safe)));
        let (mounted, publisher) = initial.mount_updatable(&["echo"]);
        let turn_one = mounted.snapshot();

        let mut replacement = ToolRegistry::new();
        replacement.register(Arc::new(Dummy("risky_write", RiskLevel::Risky)));
        let revision = publisher.publish(&replacement, &["risky_write"]);
        let turn_two = mounted.snapshot();

        assert_eq!(revision, ToolCatalogRevision(1));
        assert_eq!(turn_one.revision(), ToolCatalogRevision(0));
        assert!(turn_one.get("echo").is_some());
        assert!(turn_one.get("risky_write").is_none());
        assert_eq!(turn_two.revision(), ToolCatalogRevision(1));
        assert!(turn_two.get("echo").is_none());
        assert!(turn_two.get("risky_write").is_some());
    }

    #[test]
    fn mounted_tools_reads_the_latest_published_snapshot() {
        let mut initial = ToolRegistry::new();
        initial.register(Arc::new(Dummy("echo", RiskLevel::Safe)));
        let (mounted, publisher) = initial.mount_updatable(&["echo"]);

        let mut replacement = ToolRegistry::new();
        replacement.register(Arc::new(Dummy("risky_write", RiskLevel::Risky)));
        publisher.publish(&replacement, &["risky_write"]);

        let defs = mounted.defs();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "risky_write");
        assert!(mounted.get("echo").is_none());
        assert!(mounted.get("risky_write").is_some());
    }

    #[tokio::test]
    async fn tool_context_without_requester_returns_null() {
        let ctx = ToolContext {
            working_dir: std::path::PathBuf::from("/"),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: ProgressSink::noop(),
            requester: None,
        };
        assert_eq!(
            ctx.request("ask", serde_json::json!({})).await,
            serde_json::Value::Null
        );
    }

    #[test]
    fn quoted_scalars_coerce_to_the_declared_type() {
        let schema = serde_json::json!({
            "properties": {
                "limit": {"type": "integer"},
                "rate": {"type": "number"},
                "force": {"type": "boolean"},
                "pattern": {"type": "string"}
            }
        });
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &coerce_tool_arguments(
                    r#"{"limit":"100","rate":"1.5","force":"true","pattern":"abc"}"#,
                    &schema
                )
            )
            .unwrap(),
            serde_json::json!({"limit": 100, "rate": 1.5, "force": true, "pattern": "abc"})
        );
    }

    #[test]
    fn number_coercion_preserves_large_integer_precision() {
        // Beyond f64's 2^53 exact range, a float round-trip would silently drop
        // digits. The `number` branch tries the exact integer forms first, so a
        // large integer declared as `number` keeps every digit (the `integer`
        // branch already did; this pins the parity).
        let schema = serde_json::json!({"properties": {"big": {"type": "number"}}});
        let coerced =
            serde_json::from_str::<serde_json::Value>(&coerce_tool_arguments(
                r#"{"big":"9007199254740993"}"#,
                &schema,
            ))
            .unwrap();
        assert_eq!(coerced["big"].as_i64(), Some(9007199254740993));
        // A genuine float still coerces through f64.
        let float_schema = serde_json::json!({"properties": {"rate": {"type": "number"}}});
        let float_coerced = serde_json::from_str::<serde_json::Value>(&coerce_tool_arguments(
            r#"{"rate":"1.5"}"#,
            &float_schema,
        ))
        .unwrap();
        assert_eq!(float_coerced["rate"].as_f64(), Some(1.5));
    }

    #[test]
    fn declared_strings_and_unparsable_values_pass_through() {
        let schema =
            serde_json::json!({"properties": {"id": {"type": "string"}, "n": {"type": "integer"}}});
        // A string field that looks like a number stays a string.
        assert_eq!(
            &*coerce_tool_arguments(r#"{"id":"123","n":"7"}"#, &schema),
            r#"{"id":"123","n":7}"#
        );
        // Not a number after all: the tool's own validation still rejects it.
        assert_eq!(
            &*coerce_tool_arguments(r#"{"n":"abc"}"#, &schema),
            r#"{"n":"abc"}"#
        );
        // The unchanged path BORROWS (no copy): the returned Cow points at the
        // input slice, so a no-coercion call allocates nothing.
        let input = r#"{"n":"abc"}"#;
        assert!(matches!(
            coerce_tool_arguments(input, &schema),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn oversized_arguments_skip_coercion_and_borrow() {
        // A multi-hundred-KB argument is not run through the DOM parse (the
        // defense-in-depth bound matching `repair_tool_args`); it is returned
        // borrowed, verbatim.
        let big = format!("{{\"n\":\"{}\"}}", "x".repeat(600 * 1024));
        let schema = serde_json::json!({"properties": {"n": {"type": "integer"}}});
        let out = coerce_tool_arguments(&big, &schema);
        assert!(matches!(out, std::borrow::Cow::Borrowed(_)));
        assert_eq!(&*out, big.as_str());
    }

    #[test]
    fn malformed_arguments_and_missing_schemas_are_returned_verbatim() {
        assert_eq!(
            &*coerce_tool_arguments("{not json", &serde_json::json!({})),
            "{not json"
        );
        let no_properties = serde_json::json!({"type": "object"});
        assert_eq!(
            &*coerce_tool_arguments(r#"{"limit":"100"}"#, &no_properties),
            r#"{"limit":"100"}"#
        );
        // Malformed JSON also borrows (the parse failed, nothing changed).
        assert!(matches!(
            coerce_tool_arguments("{not json", &serde_json::json!({})),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn array_form_type_declarations_are_coerced_too() {
        // JSON Schema allows `type` to be an array; the optional-numeric shape
        // (`["integer","null"]`) is common and must not be skipped — a quoted
        // scalar in such a field is coerced exactly like the string form. The
        // first coercible member wins; a non-coercible array (all `string`/`null`)
        // is left untouched.
        let schema = serde_json::json!({
            "properties": {
                "optional_count": {"type": ["integer", "null"]},
                "optional_flag": {"type": ["boolean", "null"]},
                "plain": {"type": ["string", "null"]}
            }
        });
        let coerced = serde_json::from_str::<serde_json::Value>(&coerce_tool_arguments(
            r#"{"optional_count":"7","optional_flag":"false","plain":"8"}"#,
            &schema,
        ))
        .unwrap();
        assert_eq!(coerced["optional_count"], serde_json::json!(7));
        assert_eq!(coerced["optional_flag"], serde_json::json!(false));
        assert_eq!(coerced["plain"], serde_json::json!("8"), "a string-only array stays a string");
        // A union that ALSO permits `string` (`["integer","string"]`) is left
        // untouched: the schema explicitly allows the string value, so coercing
        // it rewrites a value the tool accepts as-is — the coercion may only fix
        // a value the schema would REJECT as a string.
        let union_schema = serde_json::json!({
            "properties": {
                "flexible": {"type": ["integer", "string"]},
                "strict": {"type": ["integer", "null"]}
            }
        });
        let union_coerced = serde_json::from_str::<serde_json::Value>(&coerce_tool_arguments(
            r#"{"flexible":"100","strict":"200"}"#,
            &union_schema,
        ))
        .unwrap();
        assert_eq!(
            union_coerced["flexible"],
            serde_json::json!("100"),
            "a string-permitting union keeps the string value: {union_coerced:?}"
        );
        assert_eq!(
            union_coerced["strict"],
            serde_json::json!(200),
            "a string-free union still coerces: {union_coerced:?}"
        );
    }
}
