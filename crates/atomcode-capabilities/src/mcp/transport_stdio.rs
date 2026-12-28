//! stdio transport for MCP servers.
//!
//! Communicates with MCP servers via subprocess stdin/stdout using JSON-RPC.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::FutureExt;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;

use super::client::{
    is_tools_changed, list_all_pages, with_server_output, McpClient, RequestDeadline,
    ToolRequestGuard, ToolsChanged, CANCELLED_TOOL_REQUEST,
};
use super::types::{CallToolResult, InitializeResult, ListToolsResult, ServerStatus};

/// Default timeout for MCP operations (30 seconds).
const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// Maximum non-protocol lines to skip before giving up.
/// Protects against servers that spam stdout with logs.
const MAX_SKIP_LINES: usize = 100;

/// Maximum wire body, including NDJSON whitespace but excluding its CRLF.
const MAX_MCP_MESSAGE_BYTES: usize = 10 * 1024 * 1024;
/// Total header block budget, including the terminating blank line.
const MAX_MCP_HEADER_BYTES: usize = 16 * 1024;

/// How much of the server's error output is kept, and shown when it fails to start.
const MAX_STDERR_BYTES: usize = 4 * 1024;
const MAX_STDERR_LINES: usize = 5;
const MAX_STDERR_CHARS: usize = 600;

/// The last of what a server wrote to stderr.
#[derive(Clone, Default)]
struct ServerStderr(Arc<std::sync::Mutex<Vec<u8>>>);

impl ServerStderr {
    /// Read `source` until it closes, keeping its end. Reading never stops while
    /// the server runs: a full pipe would block it.
    async fn collect(self, mut source: impl tokio::io::AsyncRead + Unpin) {
        let mut chunk = [0u8; 1024];
        while let Ok(count @ 1..) = source.read(&mut chunk).await {
            let mut kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
            kept.extend_from_slice(&chunk[..count]);
            if kept.len() > MAX_STDERR_BYTES {
                let excess = kept.len() - MAX_STDERR_BYTES;
                // From a line's start: half of a configured value could not be
                // recognised and taken out.
                let cut = kept[excess..]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(kept.len(), |newline| excess + newline + 1);
                kept.drain(..cut);
            }
        }
    }

    /// Its last lines as plain text, with the values configured for the server's
    /// environment — where its secrets are — taken out.
    fn tail(&self, env: &BTreeMap<String, String>) -> Option<String> {
        let kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut text = plain_text(&String::from_utf8_lossy(&kept));
        for value in env.values().filter(|value| value.len() >= 6) {
            text = text.replace(value.as_str(), "[redacted]");
        }
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let shown = lines[lines.len().saturating_sub(MAX_STDERR_LINES)..].join(" | ");
        let excess = shown.chars().count().saturating_sub(MAX_STDERR_CHARS);
        let shown: String = shown.chars().skip(excess).collect();
        (!shown.is_empty()).then_some(shown)
    }
}

/// `text` without terminal escape sequences and other control characters.
fn plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next_if_eq(&'[').is_some() {
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
        } else if c == '\n' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// stdio-based MCP client.
pub struct StdioClient {
    server_name: String,
    required_experimental_capabilities: BTreeMap<String, u64>,
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    /// The project it serves; `None` is wherever this process runs.
    working_dir: Option<std::path::PathBuf>,
    timeout_ms: u64,
    status: Arc<Mutex<ServerStatus>>,
    next_id: Arc<AtomicU64>,
    process: Arc<Mutex<Option<Child>>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    reader: Arc<Mutex<Option<BufReader<ChildStdout>>>>,
    /// What the current process has written to stderr, and the task reading it.
    stderr: Arc<Mutex<Option<(ServerStderr, tokio::task::JoinHandle<()>)>>>,
    /// First response line peeked during startup drain (NDJSON or `Content-Length:`), not yet consumed.
    preread_line: Arc<Mutex<Option<String>>>,
    tools_changed: Option<ToolsChanged>,
    /// Serialize request/response round-trips.
    ///
    /// MCP over stdio is a single ordered byte stream. Allowing concurrent
    /// in-flight requests can lead to response mix-ups or one caller
    /// consuming the other's response, causing timeouts.
    request_lock: Arc<Mutex<()>>,
    /// Keeps an operation's request, recovery decision, and optional retry in
    /// one critical section. Without this, a request from the failed generation
    /// can overlap the replacement process's initialize handshake.
    operation_lock: Arc<Mutex<()>>,
    /// Serializes teardown + respawn. Concurrent callers that observe the same
    /// dead pipe share one reconnect instead of spawning duplicate servers.
    reconnect_lock: Arc<Mutex<()>>,
    /// Wakes operations that arrived while an uncertain tool call's transport
    /// was being rebuilt in the background.
    recovery_notify: Arc<Notify>,
    /// Remains true for the complete detached-recovery lifecycle. This cannot
    /// be inferred from `status`: reconnect deliberately transitions through
    /// `Failed` while tearing down the old generation.
    recovery_in_progress: Arc<AtomicBool>,
    /// Cancels detached recovery when the registry drops the owning client.
    recovery_cancel: CancellationToken,
    /// Only the registry-owned instance tears down the shared subprocess.
    /// Internal recovery clones must leave it alive when their task completes.
    owns_transport_lifetime: bool,
    /// Advances after every successful initialize handshake. A waiter compares
    /// its failed generation after taking `reconnect_lock` to detect that another
    /// caller already repaired the connection.
    connection_generation: Arc<AtomicU64>,
    /// A dispatched tool future was dropped before its result was reconciled.
    /// The stream is no longer usable; the end of the turn replaces it.
    abandoned_generation: Arc<AtomicU64>,
}

#[derive(Debug)]
struct StdioConnectionClosed(&'static str);

impl std::fmt::Display for StdioConnectionClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for StdioConnectionClosed {}

#[derive(Debug)]
struct StdioProtocolError(String);
impl std::fmt::Display for StdioProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for StdioProtocolError {}
fn protocol_error(error: impl std::fmt::Display) -> anyhow::Error {
    anyhow::Error::new(StdioProtocolError(error.to_string()))
}

#[derive(Debug)]
struct RequestAttemptError {
    error: anyhow::Error,
    generation: u64,
    request_may_have_been_sent: bool,
}

impl StdioClient {
    /// Requirements belong to this connection's lifetime and cannot be changed
    /// after construction. They grant no approval or tool authority.
    pub fn new_with_required_experimental_capabilities(
        server_name: String,
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        timeout_ms: Option<u64>,
        requirements: BTreeMap<String, u64>,
    ) -> Self {
        let mut client = Self::new(server_name, command, args, env, timeout_ms);
        client.required_experimental_capabilities = requirements;
        client
    }

    /// Run the server in `dir`, when there is such a directory. One daemon serves many
    /// projects from a directory that is none of them.
    pub fn in_dir(mut self, dir: Option<std::path::PathBuf>) -> Self {
        self.working_dir = dir.filter(|dir| dir.is_dir());
        self
    }

    /// Create a new stdio client.
    pub fn new(
        server_name: String,
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        timeout_ms: Option<u64>,
    ) -> Self {
        Self {
            server_name,
            required_experimental_capabilities: BTreeMap::new(),
            command,
            args,
            env,
            working_dir: None,
            timeout_ms: timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
            status: Arc::new(Mutex::new(ServerStatus::Disconnected)),
            next_id: Arc::new(AtomicU64::new(1)),
            process: Arc::new(Mutex::new(None)),
            stdin: Arc::new(Mutex::new(None)),
            reader: Arc::new(Mutex::new(None)),
            stderr: Arc::new(Mutex::new(None)),
            preread_line: Arc::new(Mutex::new(None)),
            tools_changed: None,
            request_lock: Arc::new(Mutex::new(())),
            operation_lock: Arc::new(Mutex::new(())),
            reconnect_lock: Arc::new(Mutex::new(())),
            recovery_notify: Arc::new(Notify::new()),
            recovery_in_progress: Arc::new(AtomicBool::new(false)),
            recovery_cancel: CancellationToken::new(),
            owns_transport_lifetime: true,
            connection_generation: Arc::new(AtomicU64::new(0)),
            abandoned_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Start the subprocess and set up communication.
    async fn start(&self) -> Result<()> {
        // On Windows, commands like `npx`, `npm` are .cmd/.bat scripts
        // that cannot be spawned directly via Command::new(). Wrap them
        // through `cmd.exe /C` so the OS can locate and execute them.
        #[cfg(target_os = "windows")]
        let (command, args) = windows_wrap_command(&self.command, &self.args);

        #[cfg(not(target_os = "windows"))]
        let (command, args) = (self.command.clone(), self.args.clone());

        let mut cmd = Command::new(&command);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        for (key, value) in &self.env {
            cmd.env(key, value);
        }
        if let Some(dir) = &self.working_dir {
            cmd.current_dir(dir);
        }

        // Runtime packages that need a fixed path (`ZIG_LIB_DIR` for zig) are
        // registered rather than written into the daemon's own environment, so
        // the variable has to be applied here as well as in the shell.
        crate::process_env::apply_async(&mut cmd);

        crate::mcp::util::suppress_console_window(&mut cmd);

        let mut child = cmd.spawn().with_context(|| {
            #[cfg(target_os = "windows")]
            {
                let msg = format!(
                    "Failed to spawn MCP server: {}. \
                     On Windows, commands like 'npx' are .cmd scripts and must \
                     be executed through 'cmd /C'. AtomCode wraps known commands \
                     automatically; if this is a custom .cmd/.bat, set command to \
                     'cmd' and add '/C' before the script name in args.",
                    self.command
                );
                msg
            }
            #[cfg(not(target_os = "windows"))]
            {
                format!("Failed to spawn MCP server: {}", self.command)
            }
        })?;

        let stdin = child.stdin.take().context("Failed to get stdin")?;
        let stdout = child.stdout.take().context("Failed to get stdout")?;
        let reader = BufReader::new(stdout);
        // Its own task ends when the pipe closes, which a process the server left
        // running can put off. Nothing waits for it.
        *self.stderr.lock().await = child.stderr.take().map(|pipe| {
            let stderr = ServerStderr::default();
            let task = tokio::spawn(stderr.clone().collect(pipe));
            (stderr, task)
        });

        *self.process.lock().await = Some(child);
        *self.stdin.lock().await = Some(stdin);
        *self.reader.lock().await = Some(reader);

        Ok(())
    }

    /// Send a request and wait for response.
    async fn send_request(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        tool_guard: Option<&ToolRequestGuard>,
    ) -> std::result::Result<serde_json::Value, RequestAttemptError> {
        let _req_guard = self.request_lock.lock().await;
        // Record the generation only after entering the serialized request
        // section. A caller may have waited here while another caller replaced
        // the process.
        let generation = self.connection_generation.load(Ordering::SeqCst);
        if method != "initialize"
            && !self.required_experimental_capabilities.is_empty()
            && !matches!(*self.status.lock().await, ServerStatus::Connected)
        {
            return Err(RequestAttemptError {
                error: anyhow::anyhow!(
                    "MCP required capabilities have not been validated for this connection"
                ),
                generation,
                request_may_have_been_sent: false,
            });
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);

        // IMPORTANT: omit `params` when it's None.
        //
        // The official JS MCP SDK's stdio transport can hang when it receives
        // `"params": null` for methods that expect params to be absent.
        let mut request = serde_json::Map::new();
        request.insert(
            "jsonrpc".to_string(),
            serde_json::Value::String("2.0".to_string()),
        );
        request.insert("id".to_string(), serde_json::Value::Number(id.into()));
        request.insert(
            "method".to_string(),
            serde_json::Value::String(method.to_string()),
        );
        let response_deadline =
            RequestDeadline::new(method, id, Duration::from_millis(self.timeout_ms))
                .reporting(self.tools_changed.clone());
        if let Some(mut p) = params {
            response_deadline.request_progress(&mut p);
            request.insert("params".to_string(), p);
        }
        let request = serde_json::Value::Object(request);

        let deadline = tokio::time::Instant::now() + Duration::from_millis(self.timeout_ms);

        // Write request (NDJSON).
        {
            let mut stdin = tokio::time::timeout_at(deadline, self.stdin.lock())
                .await
                .with_context(|| {
                    format!(
                        "MCP request {method} timed out after {}ms waiting for stdin",
                        self.timeout_ms
                    )
                })
                .map_err(|error| RequestAttemptError {
                    error,
                    generation,
                    request_may_have_been_sent: false,
                })?;
            let stdin = stdin.as_mut().ok_or_else(|| RequestAttemptError {
                error: anyhow::Error::new(StdioConnectionClosed("MCP stdin closed")),
                generation,
                request_may_have_been_sent: false,
            })?;

            let mut body = serde_json::to_vec(&request).map_err(|error| RequestAttemptError {
                error: error.into(),
                generation,
                request_may_have_been_sent: false,
            })?;
            body.push(b'\n');
            // Once write_all starts, a failure can still mean that a partial or
            // complete request reached the server. Treat the outcome as unknown
            // so side-effecting tools are never replayed automatically.
            if let Some(guard) = tool_guard {
                guard.dispatched(generation);
            }
            tokio::time::timeout_at(deadline, stdin.write_all(&body))
                .await
                .with_context(|| {
                    format!(
                        "MCP request {method} timed out after {}ms while writing",
                        self.timeout_ms
                    )
                })
                .map_err(|error| RequestAttemptError {
                    error,
                    generation,
                    request_may_have_been_sent: true,
                })?
                .map_err(|error| RequestAttemptError {
                    error: error.into(),
                    generation,
                    request_may_have_been_sent: true,
                })?;
            tokio::time::timeout_at(deadline, stdin.flush())
                .await
                .with_context(|| {
                    format!(
                        "MCP request {method} timed out after {}ms while flushing",
                        self.timeout_ms
                    )
                })
                .map_err(|error| RequestAttemptError {
                    error,
                    generation,
                    request_may_have_been_sent: true,
                })?
                .map_err(|error| RequestAttemptError {
                    error: error.into(),
                    generation,
                    request_may_have_been_sent: true,
                })?;
        }

        // The write, flush, and read phases use one operation deadline, which the
        // server moves only by reporting progress on a tool call.
        let result = response_deadline
            .within(self.recv_jsonrpc_response(id, &response_deadline))
            .await
            .with_context(|| {
                format!(
                    "MCP request {} timed out after {}ms",
                    method, self.timeout_ms
                )
            })
            .map_err(|error| RequestAttemptError {
                error,
                generation,
                request_may_have_been_sent: true,
            })?
            .map_err(|error| RequestAttemptError {
                error,
                generation,
                request_may_have_been_sent: true,
            })?;

        if let Some(error) = result.error {
            return Err(RequestAttemptError {
                error: anyhow::anyhow!("MCP error {} (code {})", error.message, error.code),
                generation,
                request_may_have_been_sent: true,
            });
        }

        result.result.ok_or_else(|| RequestAttemptError {
            error: anyhow::anyhow!("MCP response missing result"),
            generation,
            request_may_have_been_sent: true,
        })
    }

    async fn initialize_connection(&self) -> Result<InitializeResult> {
        super::requirements::validate(&self.required_experimental_capabilities)?;
        *self.status.lock().await = ServerStatus::Connecting;
        self.start().await?;
        let answered = async {
            self.drain_startup_messages().await?;
            self.send_request("initialize", Some(super::types::initialize_params()), None)
                .await
                .map_err(|attempt| attempt.error)
        }
        .await;
        let answer = match answered {
            Ok(answer) => answer,
            Err(error) => return Err(self.explain_failed_start(error).await),
        };
        let result: InitializeResult =
            serde_json::from_value(answer).context("Failed to parse initialize result")?;

        super::requirements::check(
            &self.required_experimental_capabilities,
            &result.capabilities,
        )?;

        {
            let mut stdin = self.stdin.lock().await;
            let stdin = stdin.as_mut().ok_or_else(|| {
                anyhow::Error::new(StdioConnectionClosed(
                    "MCP stdin closed before initialized notification",
                ))
            })?;
            let notification = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            });
            let mut body = serde_json::to_vec(&notification)?;
            body.push(b'\n');
            stdin.write_all(&body).await?;
            stdin.flush().await?;
        }

        *self.status.lock().await = ServerStatus::Connected;
        self.connection_generation.fetch_add(1, Ordering::SeqCst);
        Ok(result)
    }

    /// `error` alone is often "Broken pipe": say how the process ended and what it
    /// printed, which is where a missing module or key is named.
    async fn explain_failed_start(&self, error: anyhow::Error) -> anyhow::Error {
        let exited = async {
            match self.process.lock().await.as_mut() {
                Some(child) => child.wait().await.ok(),
                None => None,
            }
        };
        // A process that closed its pipes is about to exit; one that is only slow
        // or talks something else is not waited for any longer than this.
        let exit = tokio::time::timeout(Duration::from_millis(300), exited)
            .await
            .ok()
            .flatten();
        let mut output = None;
        if let Some((stderr, task)) = self.stderr.lock().await.as_mut() {
            if exit.is_some() {
                let _ = tokio::time::timeout(Duration::from_millis(300), task).await;
            }
            output = stderr.tail(&self.env);
        }
        let summary = match exit {
            Some(status) => format!("MCP server exited while starting ({status})"),
            None => format!("{error:#}"),
        };
        match (exit, output) {
            (_, Some(output)) => error.context(with_server_output(&summary, &output)),
            (Some(_), None) => error.context(summary),
            (None, None) => error,
        }
    }

    async fn clear_transport(&self) {
        let stdin = self.stdin.lock().await.take();
        let reader = self.reader.lock().await.take();
        self.preread_line.lock().await.take();
        let child = self.process.lock().await.take();
        if let Some(child) = child {
            stop_owned_process(child, stdin, reader).await;
        }
    }

    async fn mark_failed(&self, message: String) {
        *self.status.lock().await = ServerStatus::Failed(message);
        self.clear_transport().await;
    }

    async fn reconnect_after_failure(
        &self,
        failed_generation: u64,
        first_error: &anyhow::Error,
    ) -> Result<()> {
        let _reconnect = self.reconnect_lock.lock().await;
        if self.connection_generation.load(Ordering::SeqCst) != failed_generation
            && matches!(&*self.status.lock().await, ServerStatus::Connected)
        {
            return Ok(());
        }

        self.mark_failed(format!("stdio connection lost: {first_error:#}"))
            .await;
        if let Err(error) = self.initialize_connection().await {
            self.mark_failed(format!("stdio reconnect failed: {error:#}"))
                .await;
            return Err(error).context("MCP stdio reconnect failed");
        }
        Ok(())
    }

    async fn mark_failed_if_generation_current(&self, failed_generation: u64, message: String) {
        let _reconnect = self.reconnect_lock.lock().await;
        if self.connection_generation.load(Ordering::SeqCst) == failed_generation {
            self.mark_failed(message).await;
        }
    }

    async fn wait_for_background_recovery(&self) -> Result<()> {
        loop {
            let notified = self.recovery_notify.notified();
            if !self.recovery_in_progress.load(Ordering::Acquire) {
                return Ok(());
            }
            tokio::time::timeout(Duration::from_millis(self.timeout_ms), notified)
                .await
                .context("MCP stdio connection recovery timed out")?;
        }
    }

    async fn reconnect_in_background(&self, failed_generation: u64, first_error: String) {
        // Publish the barrier before spawning: a queued operation must never
        // race ahead and write another request into the uncertain generation.
        self.recovery_in_progress.store(true, Ordering::Release);
        *self.status.lock().await = ServerStatus::Connecting;
        let client = self.clone_for_recovery();
        tokio::spawn(async move {
            let error = anyhow::anyhow!(first_error);
            tokio::select! {
                _ = client.recovery_cancel.cancelled() => {
                    // The registry/runtime owner went away while recovery was
                    // in flight. Finish teardown here in case the owner's
                    // best-effort Drop could not acquire the process lock.
                    client.clear_transport().await;
                }
                _ = client.reconnect_after_failure(failed_generation, &error) => {}
            }
            client.recovery_in_progress.store(false, Ordering::Release);
            client.recovery_notify.notify_waiters();
        });
    }

    /// Clone the shared transport state for one detached recovery task.
    ///
    /// This is intentionally not a public `Clone` implementation: only the
    /// registry-owned instance controls the subprocess lifetime.
    fn clone_for_recovery(&self) -> Self {
        Self {
            server_name: self.server_name.clone(),
            required_experimental_capabilities: self.required_experimental_capabilities.clone(),
            command: self.command.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
            working_dir: self.working_dir.clone(),
            timeout_ms: self.timeout_ms,
            status: self.status.clone(),
            next_id: self.next_id.clone(),
            process: self.process.clone(),
            stdin: self.stdin.clone(),
            reader: self.reader.clone(),
            stderr: self.stderr.clone(),
            preread_line: self.preread_line.clone(),
            tools_changed: self.tools_changed.clone(),
            request_lock: self.request_lock.clone(),
            operation_lock: self.operation_lock.clone(),
            reconnect_lock: self.reconnect_lock.clone(),
            recovery_notify: self.recovery_notify.clone(),
            recovery_in_progress: self.recovery_in_progress.clone(),
            recovery_cancel: self.recovery_cancel.clone(),
            owns_transport_lifetime: false,
            connection_generation: self.connection_generation.clone(),
            abandoned_generation: self.abandoned_generation.clone(),
        }
    }

    async fn send_request_with_reconnect(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        retry_after_send: bool,
    ) -> Result<serde_json::Value> {
        tokio::select! {
            biased;
            _ = self.recovery_cancel.cancelled() => anyhow::bail!("MCP transport is shut down"),
            result = self.send_request_with_reconnect_open(method, params, retry_after_send) => result,
        }
    }

    async fn send_request_with_reconnect_open(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        retry_after_send: bool,
    ) -> Result<serde_json::Value> {
        let _operation = self.operation_lock.lock().await;
        self.send_request_locked(method, params, retry_after_send)
            .await
    }

    /// Caller holds operation_lock across related control and tool RPCs.
    async fn send_request_locked(
        &self,
        method: &str,
        params: Option<Value>,
        retry_after_send: bool,
    ) -> Result<Value> {
        if self.abandoned_generation.load(Ordering::SeqCst) != 0 {
            anyhow::bail!(CANCELLED_TOOL_REQUEST);
        }
        self.wait_for_background_recovery().await?;
        let guard = matches!(method, "tools/call")
            .then(|| ToolRequestGuard::new(self.abandoned_generation.clone()));
        let result = async {
            match self
                .send_request(method, params.clone(), guard.as_ref())
                .await
            {
                Ok(value) => Ok(value),
                Err(attempt) if is_reconnectable_stdio_error(&attempt.error) => {
                    if attempt.request_may_have_been_sent && !retry_after_send {
                        let first_error = format!("{:#}", attempt.error);
                        self.reconnect_in_background(attempt.generation, first_error)
                            .await;
                        return Err(attempt.error).context(
                        "MCP tool execution result is unknown; request was not replayed to avoid \
                         duplicate side effects, and stdio recovery continues in the background",
                    );
                    }
                    if let Err(reconnect_error) = self
                        .reconnect_after_failure(attempt.generation, &attempt.error)
                        .await
                    {
                        return Err(reconnect_error);
                    }
                    match self.send_request(method, params, guard.as_ref()).await {
                        Ok(value) => Ok(value),
                        Err(retry) => {
                            if is_reconnectable_stdio_error(&retry.error) {
                                self.mark_failed_if_generation_current(
                                    retry.generation,
                                    format!(
                                        "stdio connection lost after reconnect: {:#}",
                                        retry.error
                                    ),
                                )
                                .await;
                            }
                            Err(retry.error).context("MCP request failed after one stdio reconnect")
                        }
                    }
                }
                Err(attempt) => Err(attempt.error),
            }
        }
        .await;
        if let Some(guard) = &guard {
            guard.disarm();
        }
        result
    }

    async fn call_tool_open(&self, tool_name: &str, arguments: Value) -> Result<CallToolResult> {
        let _operation = self.operation_lock.lock().await;
        self.wait_for_background_recovery().await?;
        let params = serde_json::json!({"name":tool_name,"arguments":arguments});
        let value = self
            .send_request_locked("tools/call", Some(params), false)
            .await?;
        serde_json::from_value(value).context("Failed to parse tools/call result")
    }
}

#[async_trait]
impl McpClient for StdioClient {
    async fn initialize(&mut self) -> Result<InitializeResult> {
        let _reconnect = self.reconnect_lock.lock().await;
        let initialized = tokio::select! {
            biased;
            _ = self.recovery_cancel.cancelled() => anyhow::bail!("MCP transport is shut down"),
            result = self.initialize_connection() => result,
        };
        match initialized {
            Ok(result) => Ok(result),
            Err(error) => {
                self.mark_failed(format!("stdio initialize failed: {error:#}"))
                    .await;
                Err(error)
            }
        }
    }

    async fn list_tools(&self) -> Result<ListToolsResult> {
        list_all_pages(|params| self.send_request_with_reconnect("tools/list", params, true)).await
    }

    async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<CallToolResult> {
        tokio::select! {
            biased;
            _ = self.recovery_cancel.cancelled() => anyhow::bail!("MCP transport is shut down"),
            result = self.call_tool_open(tool_name, arguments) => result,
        }
    }

    fn on_tools_changed(&mut self, changed: ToolsChanged) {
        self.tools_changed = Some(changed);
    }

    /// Between requests nobody reads stdout. Take the notifications already
    /// waiting there; anything else is left for the next request.
    async fn read_notices(&self) {
        // A request in progress reads them itself.
        let Ok(_operation) = self.operation_lock.try_lock() else {
            return;
        };
        let (Ok(mut reader), Ok(mut preread)) =
            (self.reader.try_lock(), self.preread_line.try_lock())
        else {
            return;
        };
        let Some(reader) = reader.as_mut() else {
            return;
        };
        for _ in 0..MAX_SKIP_LINES {
            if preread.is_some() {
                return;
            }
            // Only a line that is complete already: one cut short here would be
            // lost to the request that needs it.
            match reader.fill_buf().now_or_never() {
                Some(Ok(waiting)) if waiting.contains(&b'\n') => {}
                _ => return,
            }
            let mut line = String::new();
            if read_bounded_line(reader, &mut line, MAX_MCP_MESSAGE_BYTES + 2)
                .await
                .is_err()
            {
                return;
            }
            match serde_json::from_str::<Value>(&line) {
                Ok(frame) if frame.get("method").is_some() && frame.get("id").is_none() => {
                    if let Some(changed) = &self.tools_changed {
                        if is_tools_changed(&frame) {
                            changed();
                        }
                    }
                }
                _ if line.trim().is_empty() => {}
                _ => *preread = Some(line),
            }
        }
    }

    async fn finish_turn(&self) -> Result<()> {
        if self.abandoned_generation.load(Ordering::SeqCst) == 0 {
            return Ok(());
        }
        // Agents that share this server can end their turns together. The lock is
        // held to the end, so the second finds the work done instead of retiring
        // the replacement, which itself starts only once the lock is free.
        let _reconnect = self.reconnect_lock.lock().await;
        let abandoned = self.abandoned_generation.load(Ordering::SeqCst);
        if abandoned == 0 {
            return Ok(());
        }
        self.clear_transport().await;
        // The old process and any late reply are gone. Its replacement starts in
        // the background, so the turn does not wait for it; the next request does.
        self.reconnect_in_background(abandoned, CANCELLED_TOOL_REQUEST.to_string())
            .await;
        // Lifted last: a request sees either this or the recovery it must wait for.
        self.abandoned_generation.store(0, Ordering::SeqCst);
        Ok(())
    }

    async fn shutdown(&self) {
        self.recovery_cancel.cancel();
        let settled = async {
            loop {
                let notified = self.recovery_notify.notified();
                if !self.recovery_in_progress.load(Ordering::Acquire) {
                    break;
                }
                notified.await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(4), settled).await;
        // Recovery relinquishes any in-progress replacement before we take the
        // same transport lock. No replacement may start after cancellation.
        let _reconnect = self.reconnect_lock.lock().await;
        self.clear_transport().await;
        *self.status.lock().await = ServerStatus::Disconnected;
    }

    fn server_name(&self) -> &str {
        &self.server_name
    }

    fn status(&self) -> ServerStatus {
        if self.recovery_cancel.is_cancelled() {
            return ServerStatus::Disconnected;
        }

        if self.abandoned_generation.load(Ordering::SeqCst) != 0 {
            return ServerStatus::Failed(CANCELLED_TOOL_REQUEST.into());
        }
        if let Ok(mut process) = self.process.try_lock() {
            if let Some(child) = process.as_mut() {
                match child.try_wait() {
                    Ok(Some(exit)) => {
                        return ServerStatus::Failed(format!(
                            "stdio process exited unexpectedly: {exit}"
                        ));
                    }
                    Err(error) => {
                        return ServerStatus::Failed(format!(
                            "failed to inspect stdio process: {error}"
                        ));
                    }
                    Ok(None) => {}
                }
            }
        }
        self.status
            .try_lock()
            .map(|s| s.clone())
            .unwrap_or(ServerStatus::Disconnected)
    }
}

impl StdioClient {
    /// Read the matching response, dispatching notifications/server requests and
    /// ignoring stale IDs under the caller's single deadline. Both NDJSON and
    /// legacy `Content-Length` framing use the same envelope validation.
    async fn recv_jsonrpc_response(
        &self,
        expected_id: u64,
        deadline: &RequestDeadline,
    ) -> Result<super::types::JsonRpcResponse> {
        let mut reader = self.reader.lock().await;
        let reader = reader
            .as_mut()
            .ok_or_else(|| anyhow::Error::new(StdioConnectionClosed("MCP stdout closed")))?;

        let mut skipped_lines = 0;
        loop {
            let line = if let Some(s) = self.preread_line.lock().await.take() {
                s
            } else {
                let mut buf = String::new();
                loop {
                    buf.clear();
                    let n = read_bounded_line(reader, &mut buf, MAX_MCP_MESSAGE_BYTES + 2).await?;
                    if n == 0 {
                        return Err(anyhow::Error::new(StdioConnectionClosed(
                            "MCP server closed stdout",
                        )));
                    }
                    if !buf.trim().is_empty() {
                        break;
                    }
                }
                buf
            };

            let wire_body = line.strip_suffix('\n').unwrap_or(&line);
            let wire_body = wire_body.strip_suffix('\r').unwrap_or(wire_body);
            if wire_body.len() > MAX_MCP_MESSAGE_BYTES {
                return Err(protocol_error("MCP stdio message exceeds 10 MiB"));
            }
            let body = wire_body.trim_start();
            // `[info] ready` is a server's log line; only an array is a frame.
            let array = body.starts_with('[').then(|| serde_json::from_str(body));
            let frame: Value = if let Some(Ok(array)) = array {
                array
            } else if body.starts_with('{') {
                serde_json::from_str(body).map_err(protocol_error)?
            } else if strip_prefix_ci(body, "content-length:").is_some() {
                read_content_length_message(reader, line).await?
            } else {
                skipped_lines += 1;
                if skipped_lines > MAX_SKIP_LINES {
                    return Err(protocol_error("MCP stdio: too many non-protocol lines"));
                }
                continue;
            };
            let object = frame
                .as_object()
                .ok_or_else(|| protocol_error("MCP frame is not an object"))?;
            if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
                return Err(protocol_error("MCP frame has invalid JSON-RPC version"));
            }
            deadline.observe(&frame);
            if let Some(method) = object.get("method") {
                if !method.is_string()
                    || object.contains_key("result")
                    || object.contains_key("error")
                {
                    return Err(protocol_error("MCP frame has invalid request envelope"));
                }
                if let Some(id) = object.get("id") {
                    // We do not advertise server-request capabilities. Reject requests
                    // explicitly rather than mistaking them for our pending response.
                    let reply = serde_json::json!({"jsonrpc":"2.0", "id":id,
                        "error":{"code":-32601,"message":"Client method not supported"}});
                    let mut stdin = self.stdin.lock().await;
                    let stdin = stdin.as_mut().ok_or_else(|| {
                        anyhow::Error::new(StdioConnectionClosed("MCP stdin closed"))
                    })?;
                    stdin.write_all(format!("{reply}\n").as_bytes()).await?;
                    stdin.flush().await?;
                }
                continue;
            }
            if !object.contains_key("id")
                || object.contains_key("result") == object.contains_key("error")
            {
                return Err(protocol_error("MCP frame has invalid response envelope"));
            }
            if object.get("id").and_then(Value::as_u64) != Some(expected_id) {
                // A late reply must never become the result of another operation.
                continue;
            }
            return serde_json::from_value(frame).map_err(protocol_error);
        }
    }

    /// Drain non-protocol lines the server may print to stdout before the first MCP message.
    ///
    /// Lines that look like NDJSON or `Content-Length` are **not** consumed; they are moved to
    /// [`Self::preread_line`] for [`Self::recv_jsonrpc_response`].
    async fn drain_startup_messages(&self) -> Result<()> {
        tokio::time::timeout(Duration::from_millis(500), async {
            for _ in 0..=MAX_SKIP_LINES {
                let mut line = String::new();
                let mut reader = self.reader.lock().await;
                let Some(r) = reader.as_mut() else {
                    return Ok(());
                };
                let read_res = tokio::time::timeout(
                    Duration::from_millis(80),
                    read_bounded_line(r, &mut line, MAX_MCP_MESSAGE_BYTES + 2),
                )
                .await;
                drop(reader);

                match read_res {
                    Err(_) | Ok(Ok(0)) => return Ok(()),
                    Ok(Err(error)) => return Err(error),
                    Ok(Ok(_)) => {
                        let js = line.trim();
                        if js.starts_with('{')
                            || js.starts_with('[')
                            || strip_prefix_ci(js, "content-length:").is_some()
                        {
                            *self.preread_line.lock().await = Some(line);
                            return Ok(());
                        }
                    }
                }
            }
            Err(protocol_error(
                "MCP stdio: too many startup non-protocol lines",
            ))
        })
        .await
        .unwrap_or(Ok(()))
    }
}

/// `prefix_lower` must be ASCII lower case.
fn strip_prefix_ci<'a>(s: &'a str, prefix_lower: &'static str) -> Option<&'a str> {
    let b = s.as_bytes();
    let p = prefix_lower.as_bytes();
    if b.len() < p.len() {
        return None;
    }
    if !b[..p.len()].eq_ignore_ascii_case(p) {
        return None;
    }
    Some(&s[p.len()..])
}

fn is_reconnectable_stdio_error(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind;

    error.chain().any(|cause| {
        if cause.downcast_ref::<StdioProtocolError>().is_some()
            || cause.downcast_ref::<StdioConnectionClosed>().is_some()
            || cause
                .downcast_ref::<tokio::time::error::Elapsed>()
                .is_some()
        {
            return true;
        }
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                ErrorKind::BrokenPipe
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::ConnectionReset
                    | ErrorKind::NotConnected
                    | ErrorKind::UnexpectedEof
                    // read_line rejects invalid UTF-8 before JSON decoding. The
                    // response stream is uncertain just as for malformed JSON.
                    | ErrorKind::InvalidData
                    | ErrorKind::TimedOut
            )
        })
    })
}

/// Check before extending the accumulator, even when no newline ever arrives.
/// The budget includes the line terminator. Callers own protocol-specific limits.
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut String,
    limit: usize,
) -> Result<usize> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            break;
        }
        let newline = available.iter().position(|&byte| byte == b'\n');
        let count = newline.map_or(available.len(), |index| index + 1);
        if count > limit.saturating_sub(bytes.len()) {
            return Err(protocol_error(format!(
                "MCP stdio line exceeds {limit} bytes"
            )));
        }
        bytes.extend_from_slice(&available[..count]);
        reader.consume(count);
        if newline.is_some() {
            break;
        }
    }
    let count = bytes.len();
    *line = String::from_utf8(bytes).map_err(protocol_error)?;
    Ok(count)
}

async fn read_content_length_message<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    mut line: String,
) -> Result<Value> {
    let mut content_length: Option<usize> = None;
    let mut header_bytes = 0;
    loop {
        if line.len() > MAX_MCP_HEADER_BYTES - header_bytes {
            return Err(protocol_error("MCP stdio headers exceed 16 KiB"));
        }
        header_bytes += line.len();
        let t = line.trim_end_matches(['\r', '\n']).trim();
        if t.is_empty() {
            break;
        }
        if let Some(rest) = strip_prefix_ci(t, "content-length:") {
            if content_length.is_some() {
                return Err(protocol_error("Duplicate Content-Length header"));
            }
            let raw = rest.trim();
            if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(protocol_error("Invalid Content-Length header"));
            }
            let length: usize = raw.parse().map_err(protocol_error)?;
            if length > MAX_MCP_MESSAGE_BYTES {
                return Err(protocol_error("MCP stdio Content-Length exceeds 10 MiB"));
            }
            content_length = Some(length);
        }
        line.clear();
        let n = read_bounded_line(reader, &mut line, MAX_MCP_HEADER_BYTES - header_bytes).await?;
        if n == 0 {
            return Err(anyhow::Error::new(StdioConnectionClosed(
                "MCP server closed stdout while reading headers",
            )));
        }
    }

    let length = content_length.ok_or_else(|| protocol_error("Missing Content-Length header"))?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(protocol_error)
}

/// On Windows, commands like `npx`, `npm`, `yarn`, `pnpm` are actually
/// `.cmd`/`.bat` scripts that cannot be spawned directly via
/// `Command::new()`. The OS `CreateProcess` API only launches `.exe`
/// files directly. This function detects such commands and wraps them
/// through `cmd.exe /C` so the OS can locate and execute the script.
///
/// If the user has already wrapped the command themselves (e.g.
/// `command: "cmd"`, `args: ["/C", "npx", ...]`), this function is a
/// no-op — `cmd` / `cmd.exe` are not in the wrap list.
///
/// The core logic is platform-independent (and testable on all platforms);
/// the `shell` parameter is `"cmd.exe"` on Windows.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn wrap_cmd_script(command: &str, args: &[String], shell: &str) -> (String, Vec<String>) {
    /// Commands that are known to be `.cmd`/`.bat` scripts on Windows.
    /// Checked case-insensitively.
    const CMD_SCRIPTS: &[&str] = &[
        "npx", "npm", "npx.cmd", "npm.cmd", "yarn", "yarn.cmd", "pnpm", "pnpm.cmd",
    ];

    let lower = command.to_ascii_lowercase();
    let needs_wrap = CMD_SCRIPTS.iter().any(|&s| lower == s)
        || lower.ends_with(".cmd")
        || lower.ends_with(".bat");

    if needs_wrap {
        let mut wrapped_args = vec!["/C".to_string(), command.to_string()];
        wrapped_args.extend(args.iter().cloned());
        (shell.to_string(), wrapped_args)
    } else {
        (command.to_string(), args.to_vec())
    }
}

/// Windows-specific entry point that passes `"cmd.exe"` as the shell.
#[cfg(target_os = "windows")]
fn windows_wrap_command(command: &str, args: &[String]) -> (String, Vec<String>) {
    wrap_cmd_script(command, args, "cmd.exe")
}

/// EOF lets a cooperative MCP server dispose its owned resources. Drain stdout
/// so disposal cannot block on a full pipe; never call a business cleanup tool.
async fn stop_owned_process(
    mut child: Child,
    stdin: Option<ChildStdin>,
    reader: Option<BufReader<ChildStdout>>,
) {
    drop(stdin);
    let graceful = async {
        let drain = async {
            if let Some(mut reader) = reader {
                let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
            }
        };
        let _ = tokio::join!(child.wait(), drain);
    };
    if tokio::time::timeout(Duration::from_secs(2), graceful)
        .await
        .is_err()
    {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
    }
    // kill_on_drop is still the fallback if cleanup is itself interrupted.
}

impl Drop for StdioClient {
    fn drop(&mut self) {
        if !self.owns_transport_lifetime {
            return;
        }
        self.recovery_cancel.cancel();
        let owned = match (
            self.process.try_lock(),
            self.stdin.try_lock(),
            self.reader.try_lock(),
        ) {
            (Ok(mut process), Ok(mut stdin), Ok(mut reader)) => process
                .take()
                .map(|child| (child, stdin.take(), reader.take())),
            _ => None,
        };
        if let Some((child, stdin, reader)) = owned {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(stop_owned_process(child, stdin, reader));
            }
            // Without an executor the owned Child drops here (kill_on_drop).
        } else if let Ok(mut process) = self.process.try_lock() {
            // Recovery can hold a pipe lock. Its cancelled branch also tears
            // down the transport; do not wait synchronously from Drop.
            if let Some(mut child) = process.take() {
                let _ = child.start_kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    async fn wait_for_cleanup_marker(marker: std::path::PathBuf) {
        tokio::task::spawn_blocking(move || {
            let began = std::time::Instant::now();
            while !marker.exists() && began.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(marker.exists(), "owned child observed stdin EOF");
        })
        .await
        .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn owned_process_observes_eof_and_uncooperative_exit_is_bounded() {
        let (keep_clock, release_clock) = std::sync::mpsc::channel::<()>();
        let clock = tokio::task::spawn_blocking(move || {
            let _ = release_clock.recv_timeout(Duration::from_secs(10));
        });
        let scratch = tempfile::tempdir().unwrap();
        for stubborn in [false, true] {
            let marker = scratch
                .path()
                .join(if stubborn { "stubborn" } else { "graceful" });
            let script = if stubborn {
                "cat >/dev/null; printf eof > \"$1\"; exec sleep 60"
            } else {
                "cat >/dev/null; printf eof > \"$1\""
            };
            let mut child = Command::new("/bin/sh")
                .args(["-c", script, "cleanup-test"])
                .arg(&marker)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let pid = child.id().unwrap();
            let stdin = child.stdin.take();
            let reader = child.stdout.take().map(BufReader::new);
            let began = tokio::time::Instant::now();
            let cleanup = tokio::spawn(stop_owned_process(child, stdin, reader));
            wait_for_cleanup_marker(marker).await;
            if stubborn {
                assert!(!cleanup.is_finished());
                tokio::time::advance(Duration::from_secs(2)).await;
            }
            cleanup.await.unwrap();
            assert_eq!(
                began.elapsed(),
                if stubborn {
                    Duration::from_secs(2)
                } else {
                    Duration::ZERO
                }
            );
            let exists = Command::new("/bin/kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .await
                .unwrap()
                .success();
            assert!(!exists, "the owned child was reaped");
        }
        drop(keep_clock);
        clock.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn dropping_stdio_client_allows_its_owned_child_to_dispose() {
        let scratch = tempfile::tempdir().unwrap();
        let marker = scratch.path().join("disposed");
        let client = StdioClient::new(
            "cleanup".into(),
            "/bin/sh".into(),
            vec![
                "-c".into(),
                "cat >/dev/null; printf eof > \"$1\"".into(),
                "cleanup-test".into(),
                marker.to_string_lossy().into_owned(),
            ],
            BTreeMap::new(),
            None,
        );
        client.start().await.unwrap();
        drop(client);
        wait_for_cleanup_marker(marker).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn turn_end_replaces_an_abandoned_transport_but_preserves_a_healthy_one() {
        tokio::time::resume(); // Real subprocess EOF, not a virtual timeout assertion.
        let scratch = tempfile::tempdir().unwrap();
        let marker = scratch.path().join("retired");
        let client = StdioClient::new(
            "turn-cleanup".into(),
            "/bin/sh".into(),
            vec![
                "-c".into(),
                "cat >/dev/null; printf eof > \"$1\"".into(),
                "cleanup-test".into(),
                marker.to_string_lossy().into_owned(),
            ],
            BTreeMap::new(),
            None,
        );
        client.start().await.unwrap();
        client.finish_turn().await.unwrap();
        assert!(
            client.process.lock().await.is_some(),
            "healthy unscoped process was retired"
        );
        assert!(!marker.exists());
        // This is the same synchronous fence armed by a dispatched future drop.
        client.abandoned_generation.store(1, Ordering::SeqCst);
        client.finish_turn().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "eof",
            "the old process is gone before the turn ends"
        );
        assert!(
            client.recovery_in_progress.load(Ordering::SeqCst),
            "its replacement is started without the turn waiting for it"
        );
        assert_eq!(client.abandoned_generation.load(Ordering::SeqCst), 0);
        client.shutdown().await;
    }

    #[tokio::test]
    async fn the_kept_error_output_is_its_plain_end_without_configured_secrets() {
        let mut printed = b"early noise\n".repeat(1000);
        printed.extend_from_slice(b"\x1b[31mError: bad key s3cret-value\x1b[0m\r\nset API_KEY\n");
        let stderr = ServerStderr::default();
        stderr.clone().collect(&printed[..]).await;
        assert!(stderr.0.lock().unwrap().len() <= MAX_STDERR_BYTES);
        let env = BTreeMap::from([("API_KEY".to_string(), "s3cret-value".to_string())]);
        let tail = stderr.tail(&env).unwrap();
        assert!(
            tail.ends_with("early noise | Error: bad key [redacted] | set API_KEY"),
            "{tail:?}"
        );
        assert_eq!(ServerStderr::default().tail(&env), None);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn bounded_lines_check_before_appending_and_preserve_following_frames() {
        for capacity in [1, 8, 1024] {
            let mut reader = BufReader::with_capacity(capacity, &b"1234\nnext\n"[..]);
            let mut line = String::new();
            assert_eq!(
                read_bounded_line(&mut reader, &mut line, 5).await.unwrap(),
                5
            );
            assert_eq!(line, "1234\n");
            read_bounded_line(&mut reader, &mut line, 5).await.unwrap();
            assert_eq!(line, "next\n");
        }
        for input in [b"123456".as_slice(), b"12345\n".as_slice()] {
            let mut reader = BufReader::with_capacity(2, input);
            let error = read_bounded_line(&mut reader, &mut String::new(), 5)
                .await
                .unwrap_err();
            assert!(error.downcast_ref::<StdioProtocolError>().is_some());
        }
        let mut reader = BufReader::new(&b"tail"[..]);
        let mut line = String::new();
        assert_eq!(
            read_bounded_line(&mut reader, &mut line, 4).await.unwrap(),
            4
        );
        assert_eq!(line, "tail");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn content_length_rejects_oversized_invalid_and_duplicate_headers_without_a_body() {
        for length in [
            "999999999999",
            "10485761",
            "184467440737095516160",
            "-1",
            "+2",
            "1.5",
            "",
            "abc",
        ] {
            // There is deliberately no body: rejection must happen from the
            // header, before waiting for or allocating its claimed bytes.
            let mut reader = BufReader::new(&b"\r\n"[..]);
            let error =
                read_content_length_message(&mut reader, format!("Content-Length: {length}\r\n"))
                    .await
                    .unwrap_err();
            assert!(
                error.downcast_ref::<StdioProtocolError>().is_some(),
                "{length}: {error:#}"
            );
        }
        for next in ["Content-Length: 2\r\n", "content-length: 3\r\n"] {
            let mut reader = BufReader::new(next.as_bytes());
            let error = read_content_length_message(&mut reader, "Content-Length: 2\r\n".into())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("Duplicate Content-Length"));
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn content_length_accepts_the_body_limit_and_keeps_the_next_frame() {
        let body = format!("\"{}\"", "x".repeat(MAX_MCP_MESSAGE_BYTES - 2));
        let input = format!("\r\n{body}{{}}\n");
        let mut reader = BufReader::new(input.as_bytes());
        let message =
            read_content_length_message(&mut reader, format!("Content-Length: {}\r\n", body.len()))
                .await
                .unwrap();
        assert_eq!(message.as_str().unwrap().len(), MAX_MCP_MESSAGE_BYTES - 2);
        let mut next = String::new();
        read_bounded_line(&mut reader, &mut next, MAX_MCP_MESSAGE_BYTES + 2)
            .await
            .unwrap();
        assert_eq!(next, "{}\n");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn content_length_limits_the_complete_header_block() {
        let first = "Content-Length: 2\r\n";
        for extra in [0, 1] {
            let padding = "x".repeat(MAX_MCP_HEADER_BYTES - first.len() - 6 + extra);
            let rest = format!("X:{padding}\r\n\r\n{{}}");
            let mut reader = BufReader::with_capacity(7, rest.as_bytes());
            let result = read_content_length_message(&mut reader, first.into()).await;
            if extra == 0 {
                assert_eq!(result.unwrap(), serde_json::json!({}));
            } else {
                assert!(result
                    .unwrap_err()
                    .downcast_ref::<StdioProtocolError>()
                    .is_some());
            }
        }
        let header = format!("X:{}", "x".repeat(MAX_MCP_HEADER_BYTES));
        let mut reader = BufReader::new(header.as_bytes());
        assert!(read_content_length_message(&mut reader, first.into())
            .await
            .is_err());
    }

    // --- Platform-independent tests for wrap_cmd_script logic ---
    // These run on ALL platforms (macOS, Linux, Windows) so we can
    // verify the wrapping logic locally without a Windows machine.

    #[test]
    fn wrap_npx() {
        let (cmd, args) = wrap_cmd_script("npx", &["-y".into(), "@pkg/server".into()], "cmd.exe");
        assert_eq!(cmd, "cmd.exe");
        assert_eq!(args, vec!["/C", "npx", "-y", "@pkg/server"]);
    }

    #[test]
    fn wrap_npx_cmd_suffix() {
        let (cmd, args) =
            wrap_cmd_script("npx.cmd", &["-y".into(), "@pkg/server".into()], "cmd.exe");
        assert_eq!(cmd, "cmd.exe");
        assert_eq!(args, vec!["/C", "npx.cmd", "-y", "@pkg/server"]);
    }

    #[test]
    fn wrap_npm() {
        let (cmd, args) = wrap_cmd_script("npm", &["install".into()], "cmd.exe");
        assert_eq!(cmd, "cmd.exe");
        assert_eq!(args, vec!["/C", "npm", "install"]);
    }

    #[test]
    fn wrap_yarn() {
        let (cmd, args) = wrap_cmd_script("yarn", &["add".into(), "lodash".into()], "cmd.exe");
        assert_eq!(cmd, "cmd.exe");
        assert_eq!(args, vec!["/C", "yarn", "add", "lodash"]);
    }

    #[test]
    fn wrap_pnpm() {
        let (cmd, args) = wrap_cmd_script("pnpm", &["install".into()], "cmd.exe");
        assert_eq!(cmd, "cmd.exe");
        assert_eq!(args, vec!["/C", "pnpm", "install"]);
    }

    #[test]
    fn wrap_custom_bat() {
        let (cmd, args) = wrap_cmd_script("my-script.bat", &["--flag".into()], "cmd.exe");
        assert_eq!(cmd, "cmd.exe");
        assert_eq!(args, vec!["/C", "my-script.bat", "--flag"]);
    }

    #[test]
    fn wrap_custom_cmd_suffix() {
        let (cmd, args) = wrap_cmd_script("build.cmd", &[], "cmd.exe");
        assert_eq!(cmd, "cmd.exe");
        assert_eq!(args, vec!["/C", "build.cmd"]);
    }

    #[test]
    fn no_wrap_exe() {
        let (cmd, args) = wrap_cmd_script("node", &["server.js".into()], "cmd.exe");
        assert_eq!(cmd, "node");
        assert_eq!(args, vec!["server.js"]);
    }

    #[test]
    fn no_wrap_already_wrapped() {
        // If user already set command to "cmd", don't double-wrap
        let (cmd, args) =
            wrap_cmd_script("cmd", &["/C".into(), "npx".into(), "-y".into()], "cmd.exe");
        assert_eq!(cmd, "cmd");
        assert_eq!(args, vec!["/C", "npx", "-y"]);
    }

    #[test]
    fn wrap_case_insensitive() {
        let (cmd, args) = wrap_cmd_script("NPX", &["-y".into(), "@pkg/server".into()], "cmd.exe");
        assert_eq!(cmd, "cmd.exe");
        assert_eq!(args, vec!["/C", "NPX", "-y", "@pkg/server"]);
    }

    #[test]
    fn wrap_preserves_original_command_in_args() {
        // The original command (with original casing) should appear in args
        let (cmd, args) = wrap_cmd_script("Npx", &["-y".into()], "cmd.exe");
        assert_eq!(cmd, "cmd.exe");
        assert_eq!(args[1], "Npx"); // original casing preserved
    }

    #[test]
    fn no_wrap_python() {
        let (cmd, args) = wrap_cmd_script("python", &["-m".into(), "server".into()], "cmd.exe");
        assert_eq!(cmd, "python");
        assert_eq!(args, vec!["-m", "server"]);
    }

    #[tokio::test]
    async fn background_recovery_barrier_survives_transient_failed_status() {
        let client = StdioClient::new(
            "test".to_string(),
            "unused".to_string(),
            Vec::new(),
            BTreeMap::new(),
            Some(1_000),
        );
        client.recovery_in_progress.store(true, Ordering::Release);
        *client.status.lock().await = ServerStatus::Failed("tearing down".to_string());

        let waiter_client = client.clone_for_recovery();
        let mut waiter =
            tokio::spawn(async move { waiter_client.wait_for_background_recovery().await });
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut waiter)
                .await
                .is_err(),
            "a transient Failed status must not let requests bypass recovery"
        );

        client.recovery_in_progress.store(false, Ordering::Release);
        client.recovery_notify.notify_waiters();
        waiter
            .await
            .expect("waiter task should complete")
            .expect("recovery barrier should open");
    }
}
