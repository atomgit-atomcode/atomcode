//! Kernel `Tool` adapter — surfaces a discovered MCP tool as a neutral kernel
//! `Tool`. Replaces core's `tool_adapter.rs` (which targeted the core Tool trait
//! with its `definition()`/`approval()` model). Here the adapter speaks the kernel
//! trait directly: split metadata accessors, `risk()` instead of `approval()`, and
//! a non-`Result` `execute` that maps every failure to `ToolResult { is_error: true }`
//! (the kernel PANIC CONTRACT: a tool must never panic).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use sha2::{Digest, Sha256};

use atomcode_kernel::tool::{RiskLevel, Tool, ToolContext, ToolResult};

use super::client::McpToolInfo;
use super::registry::McpRegistry;

/// Replace every character that OpenAI/litellm forbids in a `function.name`
/// (anything outside `[a-zA-Z0-9_-]`) with `-`. Real MCP servers routinely
/// declare server/tool names containing spaces, dots, colons or CJK characters;
/// unsanitized they break the whole request with a 400
/// `invalid_request_error` (see issue #1289).
pub fn sanitize_name_segment(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Conservative OpenAI-compatible upper bound for a function name.
pub const MAX_MCP_TOOL_NAME_LEN: usize = 64;

/// The name the LLM sees for an MCP tool. Keeps the `mcp__{server}__{tool}`
/// shape for already-valid names. Invalid or overlong names receive a stable
/// hash suffix derived from the length-delimited original identity, so two
/// names that sanitize to the same readable prefix remain distinct.
pub fn mcp_tool_full_name(server: &str, tool: &str) -> String {
    let raw = format!("mcp__{server}__{tool}");
    if raw.len() <= MAX_MCP_TOOL_NAME_LEN
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return raw;
    }

    let readable = format!(
        "mcp__{}__{}",
        sanitize_name_segment(server),
        sanitize_name_segment(tool)
    );
    let mut hasher = Sha256::new();
    hasher.update((server.len() as u64).to_be_bytes());
    hasher.update(server.as_bytes());
    hasher.update((tool.len() as u64).to_be_bytes());
    hasher.update(tool.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    let suffix = format!("__{}", &digest[..32]);
    let prefix_len = MAX_MCP_TOOL_NAME_LEN - suffix.len();
    format!("{}{}", &readable[..readable.len().min(prefix_len)], suffix)
}

/// What the name of every tool of `server` starts with, whichever form
/// [`mcp_tool_full_name`] gave it. Can also match another server whose name goes
/// on from this one's.
pub fn mcp_tool_name_prefix(server: &str) -> String {
    let mut prefix = format!("mcp__{}__", sanitize_name_segment(server));
    // A long name keeps this many readable characters before its hash.
    prefix.truncate(MAX_MCP_TOOL_NAME_LEN - "__".len() - 32);
    prefix
}

/// A digest of what the server says the tool does and takes. Keys are put in order
/// first, so a server that lists them differently each time still names one tool.
fn definition_identity(info: &McpToolInfo) -> String {
    let mut definition = json!([info.description, info.input_schema, info.read_only]);
    definition.sort_all_objects();
    format!("{:x}", Sha256::digest(definition.to_string()))
}

/// Wraps one MCP tool (`server` + `tool`) as a kernel `Tool`. The LLM sees it as
/// `mcp__{server}__{tool}`; calls route through the shared [`McpRegistry`].
pub struct McpToolAdapter {
    registry: Arc<McpRegistry>,
    server: String,
    tool: String,
    full_name: String,
    description: String,
    schema: serde_json::Value,
    /// Server-declared `annotations.readOnlyHint` — a read-only tool has no side
    /// effects, so it is `Safe` (no approval) and allowed during plan mode.
    read_only: bool,
    /// See [`definition_identity`].
    definition: String,
    team_role: Option<String>,
}

impl McpToolAdapter {
    /// Build an adapter from a discovered tool's [`McpToolInfo`] and the live
    /// registry that owns the server connection.
    /// Alias collisions fail closed so an
    /// external server cannot replace another tool under an approved name.
    pub fn new(registry: Arc<McpRegistry>, info: McpToolInfo) -> Result<Self, String> {
        let full_name = mcp_tool_full_name(&info.server_name, &info.tool_name);
        let description = if info.description.is_empty() {
            format!(
                "MCP tool from server '{}'. See input schema for details.",
                info.server_name
            )
        } else {
            format!("[MCP:{}] {}", info.server_name, info.description)
        };
        registry.register_tool_alias(&full_name, &info.server_name, &info.tool_name)?;
        Ok(Self {
            registry,
            definition: definition_identity(&info),
            server: info.server_name,
            tool: info.tool_name,
            full_name,
            description,
            schema: info.input_schema,
            read_only: info.read_only,
            team_role: None,
        })
    }

    /// Construct only for an explicitly authorized, discovered read-only query.
    pub fn for_team(registry: Arc<McpRegistry>, name: &str, role: &str) -> Option<Self> {
        let info = registry.team_query_info(name, role)?;
        let mut adapter = Self::new(registry, info).ok()?;
        adapter.team_role = Some(role.to_owned());
        Some(adapter)
    }

    /// The mounted name (`mcp__{server}__{tool}`).
    pub fn full_name(&self) -> &str {
        &self.full_name
    }
}

#[async_trait]
impl Tool for McpToolAdapter {
    fn name(&self) -> &str {
        &self.full_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.schema.clone()
    }

    /// MCP servers are external code, so `Risky` by default — the approval middleware
    /// gates the call (the kernel never sandboxes). EXCEPTION: a server configured
    /// `trust: true`, or a tool on its `autoApprove` allowlist (or granted "Always"),
    /// is `Safe` so it skips the prompt — this is what makes `.mcp.json` trust actually
    /// take effect (it was silently ignored before). The `mcp__{server}__{tool}` name
    /// conveys the origin to the prompt when it does fire.
    fn risk(&self, _args: &str) -> RiskLevel {
        // A server-declared read-only tool has no side effects → Safe (no approval),
        // matching codex's `readOnlyHint` handling. Otherwise trust/auto-approve decide.
        if self.read_only
            || self.registry.is_server_trusted(&self.server)
            || self.registry.is_tool_auto_approved(&self.full_name)
        {
            RiskLevel::Safe
        } else {
            RiskLevel::Risky
        }
    }

    /// Server-declared `annotations.readOnlyHint`. Plan mode reads this to allow
    /// read-only external queries (distinct from `risk()`, which also folds in trust).
    fn read_only_hint(&self) -> bool {
        self.read_only
    }

    /// "Always" approves THIS tool (`mcp__{server}__{tool}`) regardless of the call's
    /// arguments — an empty scope keys the grant on the tool name alone. Without this
    /// the default per-args grant means a differing query re-prompts every time.
    fn always_grant_scope(&self, _args: &str) -> String {
        String::new()
    }

    /// The program or address behind the server, and what it says this tool is: a
    /// server pointed at another one asks again although its tools keep their names,
    /// and so does a tool the same server has since redefined.
    fn grant_identity(&self) -> String {
        format!(
            "{}\u{0}{}",
            self.registry.connection_identity(&self.server),
            self.definition
        )
    }

    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        if ctx.cancel.is_cancelled() {
            return ToolResult {
                content: "MCP tool cancelled before dispatch; no request was sent.".into(),
                is_error: true,
                ..ToolResult::default()
            };
        }
        let trimmed = args.trim();
        let arguments: serde_json::Value = if trimmed.is_empty() || trimmed == "{}" {
            json!({})
        } else {
            match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(e) => {
                    return ToolResult {
                        call_id: String::new(),
                        content: format!("invalid MCP tool arguments: {e}"),
                        is_error: true,
                        images: vec![],
                    };
                }
            }
        };

        let response = tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => {
                return ToolResult {
                    content: "MCP tool cancelled; an already dispatched operation may have taken effect. Its result is unverified; do not replay it. The server reconnects by itself when this turn ends; re-observe the actual state before acting on it again.".into(),
                    is_error: true,
                    ..ToolResult::default()
                };
            }
            response = async {
                if let Some(role) = &self.team_role {
                    self.registry.call_team_query(&self.server, &self.tool, arguments, role).await
                } else {
                    self.registry.call_tool(&self.server, &self.tool, arguments).await
                }
            } => response,
        };
        match response {
            Ok(result) => {
                if result
                    .content
                    .iter()
                    .any(|block| matches!(block, super::types::ContentBlock::Image { .. }))
                {
                    tokio::task::spawn_blocking(move || super::result::into_tool_result(result))
                        .await
                        .unwrap_or_else(|_| ToolResult {
                            is_error: true,
                            content: "MCP tool executed, but image processing failed.".into(),
                            ..ToolResult::default()
                        })
                } else {
                    super::result::into_tool_result(result)
                }
            }
            Err(e) => ToolResult {
                call_id: String::new(),
                content: e.to_string(),
                is_error: true,
                images: vec![],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(server: &str, tool: &str) -> McpToolInfo {
        McpToolInfo {
            server_name: server.to_string(),
            tool_name: tool.to_string(),
            description: String::new(),
            input_schema: json!({}),
            read_only: false,
        }
    }

    #[test]
    fn trusted_server_makes_its_tools_safe() {
        let reg = Arc::new(McpRegistry::new("/nonexistent/tree"));
        reg.mark_server_trusted("docs");
        let adapter = McpToolAdapter::new(reg, info("docs", "query")).unwrap();
        assert_eq!(adapter.risk("{}"), RiskLevel::Safe);
    }

    #[test]
    fn untrusted_server_tool_is_risky() {
        let reg = Arc::new(McpRegistry::new("/nonexistent/tree"));
        let adapter = McpToolAdapter::new(reg, info("docs", "query")).unwrap();
        assert_eq!(adapter.risk("{}"), RiskLevel::Risky);
        assert!(
            !adapter.read_only_hint(),
            "unannotated tool is not read-only"
        );
    }

    #[test]
    fn read_only_hint_tool_is_safe_even_when_untrusted() {
        // A server-declared read-only tool (readOnlyHint: true) has no side effects →
        // Safe (skips approval) and exposes read_only_hint() for plan mode.
        let reg = Arc::new(McpRegistry::new("/nonexistent/tree"));
        let mut ro = info("docs", "query");
        ro.read_only = true;
        let adapter = McpToolAdapter::new(reg, ro).unwrap();
        assert_eq!(adapter.risk("{}"), RiskLevel::Safe);
        assert!(adapter.read_only_hint());
    }

    #[test]
    fn a_standing_approval_is_for_the_tool_as_the_server_defined_it() {
        let reg = Arc::new(McpRegistry::new("/nonexistent/tree"));
        let key = |change: &dyn Fn(&mut McpToolInfo)| {
            let mut tool = info("docs", "query");
            tool.description = "Search the docs".into();
            tool.input_schema = json!({"type":"object","properties":{"a":{},"b":{}}});
            change(&mut tool);
            let tool = McpToolAdapter::new(reg.clone(), tool).unwrap();
            atomcode_kernel::tool::grant_key(tool.name(), "", &tool)
        };
        let approved = key(&|_| {});
        assert_eq!(approved, key(&|_| {}));
        // The same definition, written in another order.
        assert_eq!(
            approved,
            key(&|tool| tool.input_schema =
                serde_json::from_str(r#"{"properties":{"b":{},"a":{}},"type":"object"}"#).unwrap())
        );
        assert_ne!(
            approved,
            key(&|tool| tool.description = "Delete the docs".into())
        );
        assert_ne!(
            approved,
            key(&|tool| tool.input_schema["properties"]["path"] = json!({}))
        );
        assert_ne!(approved, key(&|tool| tool.read_only = true));
    }

    #[test]
    fn auto_approved_tool_is_safe_but_only_that_tool() {
        let reg = Arc::new(McpRegistry::new("/nonexistent/tree"));
        reg.mark_tool_auto_approved("mcp__docs__query");
        assert_eq!(
            McpToolAdapter::new(reg.clone(), info("docs", "query"))
                .unwrap()
                .risk("{}"),
            RiskLevel::Safe
        );
        // A different tool from the same server is NOT covered.
        assert_eq!(
            McpToolAdapter::new(reg, info("docs", "search"))
                .unwrap()
                .risk("{}"),
            RiskLevel::Risky
        );
    }

    #[test]
    fn always_grant_scope_is_tool_wide_not_per_args() {
        let adapter = McpToolAdapter::new(
            Arc::new(McpRegistry::new("/nonexistent/tree")),
            info("docs", "query"),
        )
        .unwrap();
        // Same scope regardless of args → "Always" persists across differing calls.
        assert_eq!(
            adapter.always_grant_scope(r#"{"q":"a"}"#),
            adapter.always_grant_scope(r#"{"q":"b"}"#)
        );
        assert_eq!(adapter.always_grant_scope("{}"), "");
    }

    /// The prefix names every tool of a server, in both forms a name can take.
    #[test]
    fn the_name_prefix_covers_plain_and_hashed_names() {
        let long = "a-server-with-a-very-long-name-that-has-to-be-shortened";
        for (server, tool) in [
            ("docs", "query"),
            ("docs", &"t".repeat(80)),
            ("文档 server.v2", "读取"),
            (long, "q"),
            (long, &"t".repeat(80)),
        ] {
            let name = mcp_tool_full_name(server, tool);
            let prefix = mcp_tool_name_prefix(server);
            assert!(name.starts_with(&prefix), "{name} / {prefix}");
        }
        assert!(!mcp_tool_full_name("docs2", "query").starts_with(&mcp_tool_name_prefix("docs")));
    }

    /// The mounted full name must be a valid OpenAI function name, i.e. only
    /// `[a-zA-Z0-9_-]` (litellm rejects any other character with a 400
    /// `invalid_request_error`). Real MCP servers routinely declare server/tool
    /// names with spaces, colons, dots — see issue #1289 where a server with
    /// such a name broke the whole request.
    #[test]
    fn full_name_sanitizes_characters_opena_llm_rejects() {
        let adapter = McpToolAdapter::new(
            Arc::new(McpRegistry::new("/nonexistent/tree")),
            info("docs w/ spaces", "query#result"),
        )
        .unwrap();
        let name = adapter.full_name();
        // No character outside the allowed set may survive into the function name.
        for ch in name.chars() {
            assert!(
                ch.is_ascii_alphanumeric() || ch == '_' || ch == '-',
                "unexpected char {ch:?} in {name:?}"
            );
        }
        assert!(name.starts_with("mcp__"), "must keep mcp__ prefix: {name}");
    }

    /// Chinese / other non-ASCII server or tool names (seen with CJK-region MCP
    /// servers) must likewise sanitize to a valid OpenAI function name.
    #[test]
    fn non_ascii_names_are_sanitized() {
        let adapter = McpToolAdapter::new(
            Arc::new(McpRegistry::new("/nonexistent/tree")),
            info("文档服务", "读取文件"),
        )
        .unwrap();
        let name = adapter.full_name();
        assert!(name.is_ascii(), "must be pure ASCII: {name}");
        for ch in name.chars() {
            assert!(
                ch.is_ascii_alphanumeric() || ch == '_' || ch == '-',
                "unexpected char {ch:?} in {name:?}"
            );
        }
    }

    #[test]
    fn valid_short_names_remain_backward_compatible() {
        assert_eq!(
            mcp_tool_full_name("docs", "query-v2"),
            "mcp__docs__query-v2"
        );
    }

    #[test]
    fn colliding_readable_names_receive_distinct_stable_aliases() {
        let dotted = mcp_tool_full_name("docs", "read.file");
        let spaced = mcp_tool_full_name("docs", "read file");
        assert_ne!(dotted, spaced);
        assert_eq!(dotted, mcp_tool_full_name("docs", "read.file"));
        assert!(dotted.len() <= MAX_MCP_TOOL_NAME_LEN);
        assert!(spaced.len() <= MAX_MCP_TOOL_NAME_LEN);
    }

    #[test]
    fn overlong_names_are_bounded_and_distinct() {
        let first = mcp_tool_full_name(&"server".repeat(20), &"tool".repeat(20));
        let second = mcp_tool_full_name(&"server".repeat(20), &format!("{}x", "tool".repeat(20)));
        assert_eq!(first.len(), MAX_MCP_TOOL_NAME_LEN);
        assert_eq!(second.len(), MAX_MCP_TOOL_NAME_LEN);
        assert_ne!(first, second);
    }

    #[test]
    fn registry_rejects_an_explicit_alias_collision() {
        let registry = Arc::new(McpRegistry::new("/nonexistent/tree"));
        registry
            .register_tool_alias("mcp__collision", "first", "tool")
            .unwrap();
        let error = registry
            .register_tool_alias("mcp__collision", "second", "tool")
            .unwrap_err();
        assert!(error.contains("alias collision"));
    }
}
