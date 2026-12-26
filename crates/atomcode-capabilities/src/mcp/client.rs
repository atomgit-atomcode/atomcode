//! MCP client trait and common utilities.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use tokio::time::Instant;

use super::types::{CallToolResult, InitializeResult, ListToolsResult, ServerStatus};

/// Information about an MCP tool.
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolInfo {
    pub server_name: String,
    pub tool_name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    /// From the server's `annotations.readOnlyHint` — true only when explicitly
    /// declared read-only. Lets plan mode allow read-only external queries.
    pub read_only: bool,
}

/// Called when a server says the tools it offers changed.
pub type ToolsChanged = Arc<dyn Fn() + Send + Sync>;

/// MCP client trait for communicating with an MCP server.
#[async_trait]
pub trait McpClient: Send + Sync {
    /// Initialize the connection to the MCP server.
    async fn initialize(&mut self) -> Result<InitializeResult>;

    /// List available tools from the server.
    async fn list_tools(&self) -> Result<ListToolsResult>;

    /// Call a tool on the server.
    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<CallToolResult>;

    /// Retire abandoned dispatched work before the current turn terminal, and
    /// make the server usable again for the next one. The abandoned call itself
    /// is never sent again.
    async fn finish_turn(&self) -> Result<()> {
        Ok(())
    }

    /// Where to report `notifications/tools/list_changed`. Set before `initialize`.
    fn on_tools_changed(&mut self, _changed: ToolsChanged) {}

    /// Take in what the server has sent since the last request, without waiting
    /// for more. For a transport that otherwise reads only during a request.
    async fn read_notices(&self) {}

    /// Await transport-owned cleanup. Stateless test/custom clients need none.
    /// Implementations must bound cleanup and must not invoke business tools.
    async fn shutdown(&self) {}

    /// Get the server name.
    fn server_name(&self) -> &str;

    /// Get the current server status.
    fn status(&self) -> ServerStatus;
}

/// Shared cancellation diagnostic; transports own their own uncertainty marker.
pub(super) const CANCELLED_TOOL_REQUEST: &str = "MCP tool call was cancelled after dispatch; result is unknown and the call was not replayed. Reconnects by itself when this turn ends; re-observe before acting.";

/// Pages of `tools/list` read from one server before it is taken to be paging
/// without end.
const MAX_TOOL_PAGES: usize = 100;

/// Every page of `tools/list`. `fetch` sends one request with the given params
/// (`None` for the first page: some servers hang on `"params": null`).
///
/// A failed page fails the listing, so a partial catalog is never taken for the
/// whole one. A server that hands back a cursor it already gave has no more to
/// say: it ignores cursors, and what it listed is complete.
pub(super) async fn list_all_pages<F, Fut>(mut fetch: F) -> Result<ListToolsResult>
where
    F: FnMut(Option<serde_json::Value>) -> Fut,
    Fut: Future<Output = Result<serde_json::Value>>,
{
    let mut tools = Vec::new();
    let mut names = HashSet::new();
    let mut cursors = HashSet::new();
    let mut params = None;
    for _ in 0..MAX_TOOL_PAGES {
        let page: ListToolsResult = serde_json::from_value(fetch(params.take()).await?)
            .context("Failed to parse tools/list result")?;
        tools.extend(
            page.tools
                .into_iter()
                .filter(|tool| names.insert(tool.name.clone())),
        );
        match page.next_cursor.filter(|cursor| !cursor.is_empty()) {
            Some(cursor) if cursors.insert(cursor.clone()) => {
                params = Some(serde_json::json!({ "cursor": cursor }));
            }
            _ => {
                return Ok(ListToolsResult {
                    tools,
                    next_cursor: None,
                })
            }
        }
    }
    anyhow::bail!("MCP server returned more than {MAX_TOOL_PAGES} pages of tools")
}

/// The longest a tool call may run on progress reports alone. A server set to a
/// longer `timeout_ms` keeps its own limit.
const MAX_PROGRESS_WAIT: Duration = Duration::from_secs(10 * 60);

/// When a request is given up on. A tool call that reports progress gets its
/// full timeout again from each report, up to a fixed total.
pub(super) struct RequestDeadline {
    timeout: Duration,
    latest: Instant,
    /// The `progressToken` this request was sent with, if it was.
    token: Option<u64>,
    at: Mutex<Instant>,
    tools_changed: Option<ToolsChanged>,
}

impl RequestDeadline {
    pub(super) fn new(method: &str, id: u64, timeout: Duration) -> Self {
        let now = Instant::now();
        Self {
            timeout,
            latest: now + timeout.max(MAX_PROGRESS_WAIT),
            token: (method == "tools/call").then_some(id),
            at: Mutex::new(now + timeout),
            tools_changed: None,
        }
    }

    /// Report a tool-list change that arrives while this request waits.
    pub(super) fn reporting(mut self, tools_changed: Option<ToolsChanged>) -> Self {
        self.tools_changed = tools_changed;
        self
    }

    /// Ask for progress reports on `params`, for a request that can use them.
    pub(super) fn request_progress(&self, params: &mut serde_json::Value) {
        if let (Some(token), Some(params)) = (self.token, params.as_object_mut()) {
            params.insert(
                "_meta".into(),
                serde_json::json!({ "progressToken": token }),
            );
        }
    }

    /// The most this request can take, for a transport with its own timer.
    pub(super) fn longest(&self) -> Duration {
        match self.token {
            Some(_) => self.timeout.max(MAX_PROGRESS_WAIT),
            None => self.timeout,
        }
    }

    /// Give the request its full timeout again if `message` is its progress, and
    /// pass on a tool-list change.
    pub(super) fn observe(&self, message: &serde_json::Value) {
        if let Some(changed) = &self.tools_changed {
            if is_tools_changed(message) {
                changed();
            }
        }
        let Some(token) = self.token else { return };
        if message.get("method").and_then(|m| m.as_str()) != Some("notifications/progress") {
            return;
        }
        let reported = message.get("params").and_then(|p| p.get("progressToken"));
        let ours = reported.is_some_and(|value| {
            value.as_u64() == Some(token)
                || value
                    .as_str()
                    .is_some_and(|text| text == token.to_string().as_str())
        });
        if ours {
            let next = (Instant::now() + self.timeout).min(self.latest);
            *self.at.lock().unwrap_or_else(|e| e.into_inner()) = next;
        }
    }

    fn at(&self) -> Instant {
        *self.at.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `work` until it finishes or the deadline, as moved meanwhile, passes.
    pub(super) async fn within<T>(
        &self,
        work: impl Future<Output = T>,
    ) -> std::result::Result<T, tokio::time::error::Elapsed> {
        tokio::pin!(work);
        loop {
            let at = self.at();
            match tokio::time::timeout_at(at, &mut work).await {
                Err(elapsed) if self.at() <= at => return Err(elapsed),
                Err(_) => {}
                done => return done,
            }
        }
    }
}

/// Whether `message` says the server's tools changed.
pub(super) fn is_tools_changed(message: &serde_json::Value) -> bool {
    message.get("id").is_none()
        && message.get("method").and_then(|method| method.as_str())
            == Some("notifications/tools/list_changed")
}

/// An HTTP server's refusal of a request, by status.
#[derive(Debug)]
pub(super) struct HttpRefusal {
    pub(super) status: reqwest::StatusCode,
    pub(super) message: String,
}

impl std::fmt::Display for HttpRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpRefusal {}

/// A remote server did not answer in time. Not used for a local process: one that
/// never answers is usually not an MCP server at all.
#[derive(Debug)]
pub(super) struct HttpTimeout(pub(super) String);

impl std::fmt::Display for HttpTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HttpTimeout {}

/// How `npx`, `uvx` and the like report that they could not reach the network.
const NETWORK_FAILURES: [&str; 6] = [
    "ECONNRESET",
    "ECONNREFUSED",
    "ETIMEDOUT",
    "ENOTFOUND",
    "EAI_AGAIN",
    "Temporary failure in name resolution",
];

/// Whether a failed connection may well succeed a little later with nothing
/// changed: the network or the remote server, not the configuration.
pub(super) fn is_temporary(error: &anyhow::Error) -> bool {
    let remote = error.chain().any(|cause| {
        if let Some(refusal) = cause.downcast_ref::<HttpRefusal>() {
            return matches!(refusal.status.as_u16(), 408 | 429 | 502 | 503 | 504);
        }
        if cause.is::<HttpTimeout>() {
            return true;
        }
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|error| error.is_connect() || error.is_timeout() || error.is_request())
    });
    remote || {
        let text = format!("{error:#}");
        text.split_once(SERVER_OUTPUT)
            .is_some_and(|(_, output)| NETWORK_FAILURES.iter().any(|name| output.contains(name)))
    }
}

/// What introduces a server's own error output in a connection error.
const SERVER_OUTPUT: &str = "; server error output: ";

/// Add the server's own error output to `error`, for the person to read.
pub(super) fn with_server_output(error: &str, output: &str) -> String {
    format!("{error}{SERVER_OUTPUT}{output}")
}

/// `error` without the server's own output. That text is whatever a third-party
/// process printed, so it stays on this machine.
pub fn without_server_output(error: &str) -> &str {
    error
        .split_once(SERVER_OUTPUT)
        .map_or(error, |(ours, _)| ours)
}

/// Publish uncertainty synchronously before a cancelled RPC releases its locks.
/// The tag is a nonzero transport generation or HTTP request identity, not data
/// from a tool result. Normal terminals disarm only this guard, never clear an
/// uncertainty marker established by another concurrently cancelled request.
pub(super) struct ToolRequestGuard {
    abandoned: std::sync::Arc<std::sync::atomic::AtomicU64>,
    dispatched: std::sync::atomic::AtomicU64,
}
impl ToolRequestGuard {
    pub(super) fn new(abandoned: std::sync::Arc<std::sync::atomic::AtomicU64>) -> Self {
        Self {
            abandoned,
            dispatched: std::sync::atomic::AtomicU64::new(0),
        }
    }
    pub(super) fn dispatched(&self, tag: u64) {
        self.dispatched
            .store(tag, std::sync::atomic::Ordering::SeqCst);
    }
    pub(super) fn disarm(&self) {
        self.dispatched
            .store(0, std::sync::atomic::Ordering::SeqCst);
    }
}
impl Drop for ToolRequestGuard {
    fn drop(&mut self) {
        let tag = self.dispatched.load(std::sync::atomic::Ordering::SeqCst);
        if tag != 0 {
            self.abandoned
                .store(tag, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn listed(pages: Vec<serde_json::Value>) -> (Result<Vec<String>>, Vec<String>) {
        let asked = Mutex::new(Vec::new());
        let pages = Mutex::new(pages.into_iter());
        let result = list_all_pages(|params| {
            let cursor = params.map_or("first".to_string(), |p| p["cursor"].to_string());
            asked.lock().unwrap().push(cursor);
            let page = pages.lock().unwrap().next();
            async move { page.context("connection lost") }
        })
        .await
        .map(|all| all.tools.into_iter().map(|tool| tool.name).collect());
        let asked = std::mem::take(&mut *asked.lock().unwrap());
        (result, asked)
    }

    #[test]
    fn a_remote_server_that_answers_too_late_is_tried_again() {
        let late = anyhow::Error::new(HttpTimeout("timed out after 5000ms".into()));
        assert!(is_temporary(&late.context("initialize")));
        assert!(!is_temporary(&anyhow::anyhow!("timed out after 5000ms")));
    }

    #[tokio::test]
    async fn every_page_of_tools_is_listed() {
        let (tools, asked) = listed(vec![
            json!({"tools":[{"name":"a"}],"nextCursor":"p2"}),
            json!({"tools":[{"name":"b"}],"nextCursor":"p3"}),
            json!({"tools":[{"name":"c"}]}),
        ])
        .await;
        assert_eq!(tools.unwrap(), ["a", "b", "c"]);
        assert_eq!(asked, ["first", "\"p2\"", "\"p3\""]);
    }

    #[tokio::test]
    async fn a_server_that_ignores_cursors_is_listed_once() {
        let page = json!({"tools":[{"name":"a"}],"nextCursor":"same"});
        let (tools, asked) = listed(vec![page.clone(), page.clone(), page]).await;
        assert_eq!(tools.unwrap(), ["a"]);
        assert_eq!(asked.len(), 2);
    }

    #[tokio::test]
    async fn a_failed_page_is_not_a_complete_listing() {
        let (tools, _) = listed(vec![json!({"tools":[{"name":"a"}],"nextCursor":"p2"})]).await;
        assert!(tools.is_err());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn only_its_own_progress_extends_a_tool_call_and_only_so_far() {
        let second = Duration::from_secs(1);
        let progress = |token| json!({"method":"notifications/progress","params":{"progressToken":token,"progress":1}});
        let run = |method: &'static str, token: u64| async move {
            let deadline = RequestDeadline::new(method, 7, 30 * second);
            let start = Instant::now();
            let reporting = async {
                loop {
                    tokio::time::sleep(20 * second).await;
                    deadline.observe(&progress(token));
                }
            };
            assert!(deadline.within::<()>(reporting).await.is_err());
            start.elapsed()
        };
        assert_eq!(run("tools/call", 7).await, MAX_PROGRESS_WAIT);
        assert_eq!(run("tools/call", 8).await, 30 * second);
        assert_eq!(run("tools/list", 7).await, 30 * second);
    }

    #[test]
    fn a_servers_own_output_can_be_left_out_of_an_error() {
        let error = with_server_output("exited", "private path");
        assert!(error.contains("private path"));
        assert_eq!(without_server_output(&error), "exited");
        assert_eq!(without_server_output("plain"), "plain");
    }
}
