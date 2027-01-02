//! AtomCode API Service
//!
//! Provides HTTP API for querying conversation history and streaming chat.
//!
//! The server logic is exposed as a library function [`run_server`] so that
//! both the standalone `atomcode-daemon` binary and (in the future) the main
//! `atomcode` program can run the API server in-process.
//!
//! ─── bot review response ledger (feat/webui-msg-send-time, PR #601) ───
//! • P2  SessionDetail.created_at (epoch seconds) 与 MessageInfo.created_at (epoch ms) 单位不一致
//!       → 本次新 commit 按 bot 推荐的方案 A 统一为毫秒:
//!         get_session_detail 赋值时 created_at/updated_at 均乘 1000,与 MessageInfo 一致;
//!         SessionDetail 字段注释标注 epoch ms (见第 262-263 行)。
//!         kernel 内部 session.created_at/updated_at 仍为秒,仅在 API 响应边界转换。
//! • P3  formatMsgTime !ts 守卫把 ts=0 误判无效 → 23fb3db4 改为 ts == null || !Number.isFinite(ts)
//! 我们愿意根据再审意见继续优化。

// Redirect ATOMCODE_HOME to a throwaway temp dir before any test in this binary
// runs, so the crate's own unit tests never persist sessions/config into the
// developer's real `~/.atomcode`. An inherited shell ATOMCODE_HOME is replaced;
// individual tests may install their own temporary home after this ctor runs.
#[cfg(test)]
#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

mod api_auth;
mod api_codingplan;
mod api_config;
mod api_cue;

mod api_dsh;
mod api_provider;
mod api_provider_accounts;
mod api_recap;
mod api_schedule;
mod api_voice;
pub mod approval_mode;
mod attention;
mod capability_admin;
mod chat_steer;
mod commands;
mod display_history;
mod git_branch;
mod git_credentials;
mod git_ops;
pub(crate) mod hub_registry;
pub(crate) mod kernel_runtime;
pub mod legacy_convert;
pub mod live_hub;
mod login_state;
#[cfg(test)]
mod login_state_tests;
mod market;
mod mention_search;
pub mod native_live;
mod package_discovery;
mod packages;
mod skillhub;

/// Reserve command names that an installed package may not take over.
///
/// The host owns these: `<product>/bin` is on `PATH`, so a package claiming
/// `git` would receive the agent's own git calls, and one claiming `bash`
/// would receive every shell the bash tool starts.
///
/// The list comes from the host rather than from this crate because only the
/// host knows which of its commands are infrastructure and which are runtimes
/// a package exists to replace (`python3`, `node`, …). A list written here
/// would drift from the host's own shim list the first time a tool is added,
/// and the drift would be silent: the new tool would simply be takeable.
pub fn reserve_package_commands(names: impl IntoIterator<Item = impl Into<String>>) {
    packages::reserve_commands(names);
}
mod project_preferences;
mod runtime_host;
#[cfg(target_os = "android")]
mod schedule_runner;
mod team_view;
mod transcript_view;
pub mod turn_outcome;
mod workbench;
/// File-sink diagnostic trace (`ctrace!` macro), enabled via `ATOMCODE_TUIX_LOG`.
/// Daemon owns this sink; the historical environment name is retained for
/// existing diagnostic scripts.
#[macro_use]
pub mod trace;
pub use kernel_runtime::{
    spawn_native_runtime_for_session_deferred,
    spawn_native_runtime_for_session_deferred_with_preprocessor, start_native_runtime,
    start_native_runtime_with_session,
};
pub use runtime_host::{
    coding_plan_rate_limit_source, coding_provider_factory, gather_plugin_skill_dirs,
    gather_plugin_skill_dirs_for, installed_plugin_hook_source,
};
mod command_menu;
pub(crate) mod live_api;
mod tool_images;
// 远端那一侧的「模式」徽标就是这个值。启动器(新 tui 的共享)要能核对它确实跟着
// 这台机器上的会话走——读得到才判得了。
pub use live_api::live_current_approval_mode;
pub use live_api::live_set_mode;
pub use live_api::live_set_working_dir;
pub use live_api::live_switch_session;
pub mod auth_token;
mod daemon_token_file;
mod webui_devices;
pub use daemon_token_file::{read as read_daemon_token_file, DaemonTokenFile};
// First-run seeding of `[market] base` for builds that ship a known market (the
// Android app). Only writes when the key is absent — see [`market::seed_base_if_absent`].
pub use market::seed_base_if_absent;
pub mod permission_bridge;
mod telemetry_scope;
pub mod webui;

pub(crate) use telemetry_scope::daemon_scope;

/// 解析 daemon 本地 token：`ATOMCODE_DAEMON_TOKEN`（非空则原样用）否则随机 mint。
/// 无论哪种来源，都会登记进 `store` 使其有效，并返回 token 字符串。
pub fn resolve_daemon_token(
    env_token: Option<String>,
    store: &auth_token::WebuiTokenStore,
) -> String {
    match env_token.filter(|s| !s.is_empty()) {
        Some(t) => {
            store.insert(t.clone());
            t
        }
        None => store.mint(),
    }
}

/// Resolves daemon authentication state for an entrypoint.
///
/// When authentication is disabled, neither token enforcement nor the local
/// token file is enabled. Otherwise the returned store contains the resolved
/// token and the same token is returned for persistence.
pub fn resolve_daemon_auth(
    no_auth: bool,
    env_token: Option<String>,
) -> (Option<auth_token::WebuiTokenStore>, Option<String>) {
    if no_auth {
        return (None, None);
    }

    let store = auth_token::WebuiTokenStore::new();
    let token = resolve_daemon_token(env_token, &store);
    (Some(store), Some(token))
}

#[cfg(test)]
mod daemon_auth_tests {
    use super::*;

    #[test]
    fn no_auth_disables_enforcement_and_token_file() {
        let (store, token_file) = resolve_daemon_auth(true, Some("ignored".into()));
        assert!(store.is_none() && token_file.is_none());
    }

    #[test]
    fn auth_uses_the_configured_token() {
        let (store, token_file) = resolve_daemon_auth(false, Some("fixed-token".into()));
        let store = store.expect("authentication should create a token store");
        assert!(store.is_valid("fixed-token"));
        assert_eq!(token_file.as_deref(), Some("fixed-token"));
    }
}

use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, request::Parts as RequestParts, HeaderValue, Method, StatusCode},
    response::{sse::Sse, IntoResponse, Json, Response},
    routing::{delete, get, post},
    Router,
};
use futures::stream::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch, Mutex, RwLock};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{AllowOrigin, CorsLayer};

use atomcode_auth as auth;
use atomcode_capabilities::session::{
    SessionManager as NativeSessionManager, SessionStoreError, WorkingDirs,
};
use atomcode_coding::CodingRuntimeEvent;
use atomcode_config::config::Config;
use atomcode_i18n::product::{t, Msg};
use atomcode_telemetry::detect_repo_origin;
use atomcode_telemetry::{
    config::{resolve, ProcessEnv},
    CliOverride, CurrentContext, Event, RepoOrigin, SessionMode, Telemetry, TelemetryState,
};

const CHAT_REQUEST_BODY_LIMIT_BYTES: usize = 32 * 1024 * 1024;

fn chat_message_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/chat",
            post(chat_stream).layer(DefaultBodyLimit::max(CHAT_REQUEST_BODY_LIMIT_BYTES)),
        )
        .route(
            "/chat/steer",
            post(chat_steer::chat_steer)
                .layer(DefaultBodyLimit::max(CHAT_REQUEST_BODY_LIMIT_BYTES)),
        )
        .route(
            "/live/message",
            post(live_api::live_message)
                .layer(DefaultBodyLimit::max(CHAT_REQUEST_BODY_LIMIT_BYTES)),
        )
}

// ============================================================================
// Shared DTOs for P0 API endpoints
// ============================================================================

/// Structured error response for all new P0 endpoints.
#[derive(Debug, Serialize)]
pub(crate) struct ApiError {
    pub success: bool,
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
}

/// Sanitized config response (never exposes api_key).
#[derive(Debug, Serialize)]
pub(crate) struct ConfigResponse {
    pub path: PathBuf,
    pub default_provider: String,
    pub default_workdir: Option<String>,
    pub vision_preprocessor_provider: Option<String>,
    pub vision_preprocessor_status: atomcode_config::vision_preprocessor::VisionPreprocessorStatus,
    pub providers: Vec<ProviderInfo>,
    /// Sanitized reusable provider accounts. Credentials never cross this API;
    /// `has_api_key` is the only credential-related field exposed to the UI.
    pub provider_accounts: Vec<ProviderAccountInfo>,
    /// Compiled provider presets used by the TUI and WebUI add-provider flows.
    /// This contains connection metadata only; no credentials are exposed.
    pub provider_presets: Vec<ProviderPresetInfo>,
    /// The generic protocols a person points at their own endpoint
    /// (OpenAI-compatible, Anthropic-compatible, OpenAI Responses, Ollama).
    /// Apart from `provider_presets` so a caller that lists vendors keeps
    /// seeing only vendors.
    pub provider_protocols: Vec<ProviderPresetInfo>,
    /// Every reasoning level this build knows, in the order a form lists them.
    pub reasoning_effort_levels: Vec<String>,
    /// Sanitized completion-notification config (webui reads it for defaults).
    pub notifications: NotificationConfigInfo,
}

/// Sanitized view of one reusable provider account and its model profiles.
#[derive(Debug, Serialize)]
pub(crate) struct ProviderAccountInfo {
    pub id: String,
    pub provider: String,
    pub display_name: Option<String>,
    #[serde(rename = "type")]
    pub provider_type: String,
    pub base_url: Option<String>,
    pub has_api_key: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub header_names: Vec<String>,
    pub model_ids: Vec<String>,
    pub legacy: bool,
    pub managed: bool,
    /// What a screen calls it: its own name, else its id, else the vendor's.
    pub label: String,
    /// The vendor or protocol it speaks, by name (`DeepSeek`, `OpenAI-compatible endpoint`).
    pub preset_name: String,
    /// It is a generic protocol pointed at a person's own endpoint.
    pub custom: bool,
    /// Its models can be listed from the endpoint.
    pub discoverable: bool,
    /// Its endpoint can be checked after a save (the chat/completions wire).
    pub probeable: bool,
}

/// Sanitized view of one compiled provider preset.
#[derive(Debug, Serialize)]
pub(crate) struct ProviderPresetInfo {
    pub id: String,
    pub display_name: String,
    #[serde(rename = "type")]
    pub provider_type: String,
    pub default_base_url: Option<String>,
    pub requires_api_key: bool,
    pub model_source: String,
    /// Its models can be listed from the endpoint.
    #[serde(default)]
    pub discoverable: bool,
    /// Vendor-supported protocol choices, with corresponding plan URLs.
    pub connections: Vec<ProviderConnectionInfo>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ProviderConnectionInfo {
    #[serde(rename = "type")]
    pub provider_type: String,
    pub base_urls: Vec<String>,
}

/// One model a provider's listing offers — the shared type, under the name
/// this API has always used.
pub(crate) use atomcode_capabilities::provider::discovery::DiscoveredModel as DiscoveredModelInfo;

/// Sanitized notification config view (subset of `NotificationConfig`).
#[derive(Debug, Serialize)]
pub(crate) struct NotificationConfigInfo {
    pub enabled: bool,
    pub min_duration_secs: u64,
    pub bell: bool,
}

/// Sanitized provider view (no api_key).
#[derive(Debug, Serialize)]
pub(crate) struct ProviderInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub provider_type: String,
    pub model: String,
    /// Effective capability after applying the Auto heuristic.
    pub supports_vision: bool,
    /// Persisted user override. `None` means Auto.
    pub supports_vision_override: Option<bool>,
    pub base_url: Option<String>,
    pub has_api_key: bool,
    pub requires_login: bool,
    pub is_default: bool,
    pub context_window: usize,
    pub max_tokens: Option<usize>,
    pub thinking_enabled: Option<bool>,
    pub thinking_budget: Option<u32>,
    pub thinking_type: Option<String>,
    pub thinking_keep: Option<String>,
    pub reasoning_history: Option<String>,
    pub reasoning_effort: Option<String>,
    pub skip_tls_verify: bool,
    pub ephemeral: bool,
    /// The account this model hangs off, when it is in the new schema or folded
    /// in from a legacy entry (whose account is itself).
    pub account: Option<String>,
    /// The model's own display name.
    pub display_name: Option<String>,
    /// The reasoning levels this model declares; `None` is no declaration.
    pub reasoning_effort_levels: Option<Vec<String>>,
    /// CodingPlan-managed: shown, never edited.
    pub managed: bool,
}

/// Login attempts stay addressable while a blocking poll is in flight. Per-record
/// synchronization prevents a concurrent poll/cancel from observing false absence.
pub(crate) type LoginSessionsStore =
    Arc<RwLock<HashMap<String, Arc<Mutex<login_state::LoginRecord>>>>>;

/// Create a structured JSON error response.
pub(crate) fn json_error(
    status: StatusCode,
    message: impl Into<String>,
) -> (StatusCode, Json<ApiError>) {
    (
        status,
        Json(ApiError {
            success: false,
            error: message.into(),
            code: None,
            retryable: None,
        }),
    )
}

pub(crate) fn coded_json_error(
    status: StatusCode,
    code: impl Into<String>,
    message: impl Into<String>,
    retryable: bool,
) -> (StatusCode, Json<ApiError>) {
    (
        status,
        Json(ApiError {
            success: false,
            error: message.into(),
            code: Some(code.into()),
            retryable: Some(retryable),
        }),
    )
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectInfo {
    /// Project hash (directory name in sessions/)
    pub hash: String,
    /// Project name (user-defined or directory name)
    pub name: String,
    /// Working directory path (from session files)
    pub working_dir: PathBuf,
    /// Optional description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Number of sessions
    pub session_count: usize,
    /// Creation timestamp
    pub created_at: u64,
    /// Last update timestamp
    pub last_updated: u64,
}

/// Current project state (working directory)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectState {
    /// Current working directory
    pub working_dir: PathBuf,
    /// Previous working directory (for /cd -)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_dir: Option<PathBuf>,
    /// Recently visited directories (max 5)
    pub recent_dirs: Vec<PathBuf>,
    /// Project name (derived from directory name)
    pub name: String,
}

/// Request to change working directory
#[derive(Debug, Deserialize)]
pub struct ChangeDirRequest {
    /// New working directory path, or "-" to go back
    pub path: String,
    /// Also persist this as the daemon's `default_workdir` in config (survives
    /// restart). When false (default), only the live in-memory project state is
    /// updated — so a webui switch sticks across page refresh but does not
    /// rewrite the configured default.
    #[serde(default)]
    pub set_default: bool,
    /// 可选：切换目录的同时恢复该项目下的指定会话（手机 App 点开历史对话）。
    /// Some 时广播 SessionSwitched（TUI 跟随 cd + 恢复该会话）而非
    /// WorkingDirChanged（cd + 开新会话）。
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Response after changing directory
#[derive(Debug, Serialize)]
pub struct ChangeDirResponse {
    /// The runtime already opened this session; callers must reuse it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub success: bool,
    pub message: String,
    pub current_dir: PathBuf,
    pub project_hash: String,
}

/// Search query parameters
#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    /// Search keyword for session name
    pub q: String,
    #[serde(default)]
    pub include_unavailable: bool,
}

#[derive(Debug, Deserialize)]
pub struct SessionsByWorkingDirQuery {
    pub working_dir: PathBuf,
}

/// Request to create a new session
#[derive(Debug, Deserialize)]
pub struct CreateSessionRequest {
    /// Isolation: only effective when `working_dir` is absent — a new UUID is
    /// generated and used as both the session id and the directory name under
    /// the current project dir (`{project_dir}/{uuid}`, created if missing).
    /// When `working_dir` is given, it is used as-is and this flag has no effect.
    #[serde(default)]
    pub isolated_workspace: bool,
    /// Optional working directory (uses current project dir if not provided)
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
    /// Optional session title
    #[serde(default)]
    pub title: Option<String>,
    /// Whether the caller (webui) has sync enabled. Only when true do we broadcast
    /// the new session to other views (sync-mode TUI / other webui tabs) so they follow.
    /// Defaults to false so sync-off webui新建对话不会牵连 TUI 新建（issue #850）。
    #[serde(default)]
    pub sync: bool,
}

/// Response for created session
#[derive(Debug, Serialize)]
pub struct CreateSessionResponse {
    pub id: String,
    pub name: String,
    pub working_dir: PathBuf,
    pub project_hash: String,
    pub created_at: u64,
}

/// Request to append externally handled messages to a session.
#[derive(Debug, Deserialize)]
pub struct AppendSessionMessagesRequest {
    /// Optional working directory (uses current project dir if not provided)
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
    pub messages: Vec<AppendSessionMessage>,
}

#[derive(Debug, Deserialize)]
pub struct AppendSessionMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Serialize)]
pub struct AppendSessionMessagesResponse {
    pub success: bool,
    pub session_id: String,
    pub message_count: usize,
    pub project_hash: String,
}

/// Session detail response
#[derive(Debug, Serialize)]
pub struct SessionDetail {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) history_seed: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) history_older: Option<display_history::Cursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_count: Option<u64>,
    /// What to ask with (`known`) to hear only whether any of this changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    pub id: String,
    pub name: String,
    pub working_dir: PathBuf,
    /// Epoch milliseconds (统一为毫秒,与 MessageInfo.created_at 一致; kernel 内部 Session.created_at 为秒,此处 API 响应边界转毫秒)。
    pub created_at: u64,
    /// Epoch milliseconds (同上)。
    pub updated_at: u64,
    pub message_count: usize,
    pub messages: Vec<MessageInfo>,
    /// Persisted todo list (from the `<id>.todos.json` sidecar). Empty when the
    /// session has no sidecar or it is stale (a rollback truncated history) —
    /// vscode then falls back to deriving todos from the messages. This survives
    /// a compaction that drained the transcript's todowrite calls (issue #1503).
    #[serde(default)]
    pub todos: Vec<atomcode_capabilities::session::manager::TodoSidecarItem>,
    /// Effective state at the snapshot boundary, including explicit clears.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub todo_state: Option<Vec<atomcode_capabilities::session::manager::TodoSidecarItem>>,
}

/// Global project state store (current working directory)
/// Process-global lock serialising `$ATOMCODE_HOME` mutations across ALL daemon
/// tests. `commands.rs` and `live_api.rs` compile into the same test binary and
/// both point `ATOMCODE_HOME` at a tempdir; without a shared lock their separate
/// per-module locks don't mutually exclude, so they race and read each other's
/// sessions root. One lock here fixes that.
#[cfg(test)]
pub(crate) fn atomcode_home_test_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

type ProjectStateStore = Arc<RwLock<ProjectState>>;

pub(crate) static DAEMON_PROJECT: std::sync::Mutex<Option<ProjectStateStore>> =
    std::sync::Mutex::new(None);

/// One admitted `/chat` operation. Aliases include both the persisted session id
/// and the browser-generated request id so either client protocol can stop it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChatOwner {
    Turn,
    Menu,
    Command,
}

struct ActiveChatOperation {
    menu_interaction: Option<command_menu::Interaction>,
    owner: ChatOwner,
    finished: CancellationToken,
    runtime: watch::Sender<Option<atomcode_coding::CodingRuntimeHandle>>,
    steers: Arc<chat_steer::ChatSteers>,
    /// The approval mode chosen while the turn runs; `None` until somebody
    /// changes the one it was started with.
    mode: Arc<watch::Sender<Option<crate::approval_mode::ApprovalMode>>>,
    session_id: Option<String>,
    /// Only the original request id proves which /chat turn a page started.
    /// The other stop aliases include the canonical session and survive rebinding.
    request_id: Option<String>,
    aliases: Vec<String>,
    cancellation: CancellationToken,
    stopped: bool,
}

#[derive(Default)]
struct ActiveChatIndex {
    operations: HashMap<String, ActiveChatOperation>,
    aliases: HashMap<String, String>,
}

/// Atomic admission and identity-aware cleanup for background `/chat` turns.
///
/// The old `HashMap<alias, CancellationToken>` overwrote an existing entry when
/// two requests targeted the same session, then let the older task remove the
/// replacement entry during cleanup. Keeping operations and aliases in one lock
/// makes single-flight admission and compare-by-operation cleanup indivisible.
#[derive(Clone, Default)]
struct ActiveChatRegistry {
    inner: Arc<RwLock<ActiveChatIndex>>,
    /// The last state published to [`fire_turn`], and the lock that keeps the
    /// two edges in order.
    ///
    /// `admit`/`complete` both release the index lock before notifying, so with
    /// a bare `fire_turn(true)`/`fire_turn(false)` a turn that ends between
    /// another one's admission and its hook call reaches the host as
    /// `true, false` in either order — the phone would then be told "idle" while
    /// a turn is running (the wakelock drops, the notification lies) or stay
    /// awake after the last turn ended. Deciding **inside** this lock, from a
    /// fresh read of the index, makes the last hook call always describe the
    /// state that is true afterwards.
    turn_published: Arc<tokio::sync::Mutex<bool>>,
}

/// How long a message waits for the turn before it to finish stopping.
const STOPPING_TURN_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

struct ActiveChatAdmission {
    operation_id: String,
    cancellation: CancellationToken,
}

#[derive(Debug)]
enum ActiveChatAdmissionError {
    SessionBusy,
    RequestBusy,
}

impl ActiveChatRegistry {
    async fn admit(
        &self,
        session_id: Option<&str>,
        request_id: Option<&str>,
    ) -> Result<ActiveChatAdmission, ActiveChatAdmissionError> {
        self.reserve(session_id, request_id, ChatOwner::Turn).await
    }

    async fn reserve(
        &self,
        session_id: Option<&str>,
        request_id: Option<&str>,
        owner: ChatOwner,
    ) -> Result<ActiveChatAdmission, ActiveChatAdmissionError> {
        let give_up = tokio::time::Instant::now() + STOPPING_TURN_WAIT;
        let mut index = loop {
            let index = self.inner.write().await;
            let existing = session_id
                .and_then(|s| index.aliases.get(s))
                .and_then(|id| index.operations.get(id));
            // A stop is answered before the turn has let go of the session. What the
            // person sends next follows that turn, it does not compete with it.
            if let Some(stopping) =
                existing.filter(|op| op.owner == ChatOwner::Turn && op.stopped && owner == op.owner)
            {
                let finished = stopping.finished.clone();
                drop(index);
                if tokio::time::timeout_at(give_up, finished.cancelled())
                    .await
                    .is_err()
                {
                    return Err(ActiveChatAdmissionError::SessionBusy);
                }
                continue;
            }
            if let Some(menu) = existing.filter(|op| {
                let abandoned = op.owner != ChatOwner::Turn && op.cancellation.is_cancelled();
                let preemptible = op.owner == ChatOwner::Menu && owner == ChatOwner::Turn;
                op.session_id.as_deref() == session_id && (abandoned || preemptible)
            }) {
                let finished = menu.finished.clone();
                menu.cancellation.cancel();
                drop(index);
                finished.cancelled().await;
                continue;
            }
            break index;
        };
        if session_id.is_some_and(|alias| index.aliases.contains_key(alias)) {
            return Err(ActiveChatAdmissionError::SessionBusy);
        }
        if request_id.is_some_and(|alias| index.aliases.contains_key(alias)) {
            return Err(ActiveChatAdmissionError::RequestBusy);
        }

        let operation_id = uuid::Uuid::new_v4().to_string();
        let cancellation = CancellationToken::new();
        let mut aliases = Vec::with_capacity(2);
        for alias in [session_id, request_id].into_iter().flatten() {
            if !aliases.iter().any(|existing| existing == alias) {
                aliases.push(alias.to_string());
            }
        }
        for alias in &aliases {
            index.aliases.insert(alias.clone(), operation_id.clone());
        }
        index.operations.insert(
            operation_id.clone(),
            ActiveChatOperation {
                menu_interaction: None,
                owner,
                finished: CancellationToken::new(),
                runtime: watch::channel(None).0,
                steers: Arc::default(),
                mode: Arc::new(watch::channel(None).0),
                session_id: session_id.map(str::to_string),
                request_id: request_id.map(str::to_string),
                aliases,
                cancellation: cancellation.clone(),
                stopped: false,
            },
        );

        let admission = ActiveChatAdmission {
            operation_id,
            cancellation,
        };
        // After releasing the index: the hook is host code and must never run
        // with this lock held.
        drop(index);
        self.publish_turn_state().await;
        Ok(admission)
    }

    /// Bind the runtime's canonical session id after a first-turn session has
    /// been allocated (or a requested id has been resolved to its canonical id).
    async fn bind_session(&self, operation_id: &str, session_id: &str) -> anyhow::Result<()> {
        let mut index = self.inner.write().await;
        if let Some(owner) = index.aliases.get(session_id) {
            if owner != operation_id {
                anyhow::bail!(t(Msg::WebChatSessionBecameActiveWhileTurn {
                    session_id: &session_id.to_string()
                }));
            }
        }
        let operation = index
            .operations
            .get_mut(operation_id)
            .ok_or_else(|| anyhow::anyhow!(t(Msg::WebChatOperationNoLongerActive)))?;
        operation.session_id = Some(session_id.to_string());
        if !operation.aliases.iter().any(|alias| alias == session_id) {
            operation.aliases.push(session_id.to_string());
        }
        index
            .aliases
            .insert(session_id.to_string(), operation_id.to_string());
        Ok(())
    }

    /// Publish the running owner's handle only under its canonical session.
    async fn bind_runtime(
        &self,
        operation_id: &str,
        session: &str,
        handle: atomcode_coding::CodingRuntimeHandle,
    ) -> bool {
        let mut index = self.inner.write().await;
        let Some(operation) = index.operations.get_mut(operation_id) else {
            return false;
        };
        if operation.stopped || operation.session_id.as_deref() != Some(session) {
            return false;
        }
        operation.runtime.send_replace(Some(handle));
        true
    }

    /// The mode changes [`Self::set_running_mode`] makes to one operation.
    async fn mode_changes(
        &self,
        operation_id: &str,
    ) -> watch::Receiver<Option<crate::approval_mode::ApprovalMode>> {
        match self.inner.read().await.operations.get(operation_id) {
            Some(operation) => operation.mode.subscribe(),
            // Never changes: nobody can address an operation that is gone.
            None => watch::channel(None).1,
        }
    }

    /// Switch the mode of the turn a session is running, from its next approval
    /// on. A session with no turn has nothing to switch, which is not an error.
    ///
    /// A turn whose runtime is still starting takes the mode when it is up (see
    /// `run_chat_turn_v2`).
    async fn set_running_mode(
        &self,
        session: &str,
        mode: crate::approval_mode::ApprovalMode,
    ) -> Result<(), atomcode_coding::RuntimeError> {
        self.change_running_mode(session, None, mode).await
    }

    /// Independent tabs may only switch their own ready turn. Verify both
    /// identities while capturing that operation's handle, never resolve it
    /// again after releasing the lock. Legacy IDE fan-out keeps its startup
    /// and no-turn semantics when no request id is supplied.
    async fn change_running_mode(
        &self,
        session: &str,
        expected_request: Option<&str>,
        mode: crate::approval_mode::ApprovalMode,
    ) -> Result<(), atomcode_coding::RuntimeError> {
        use atomcode_coding::RuntimeError;
        let (handle, chosen) = {
            let index = self.inner.read().await;
            let Some(operation) = index
                .aliases
                .get(session)
                .and_then(|id| index.operations.get(id))
                .filter(|op| op.owner == ChatOwner::Turn && !op.stopped)
            else {
                if expected_request.is_some() {
                    return Err(RuntimeError::Unavailable);
                }
                return Ok(());
            };
            if let Some(request) = expected_request {
                if request == session
                    || operation.session_id.as_deref() != Some(session)
                    || operation.request_id.as_deref() != Some(request)
                    || operation.cancellation.is_cancelled()
                {
                    return Err(RuntimeError::Unavailable);
                }
            }
            let Some(handle) = operation.runtime.borrow().clone() else {
                if expected_request.is_some() {
                    return Err(RuntimeError::Unavailable);
                }
                // Under the index lock, so `bind_runtime` cannot slip between
                // the check and this: the turn reads it once it is bound.
                operation.mode.send_replace(Some(mode));
                return Ok(());
            };
            (handle, operation.mode.clone())
        };
        // Whoever answers approvals must never be more permissive than the
        // runtime: it hears of a stricter mode first, and of Auto last.
        let auto = mode == crate::approval_mode::ApprovalMode::Auto;
        let before = (!auto).then(|| chosen.send_replace(Some(mode)));
        let result = handle.set_mode(live_api::native_runtime_mode(mode)).await;
        match (&result, before) {
            (Ok(()), _) if auto => {
                chosen.send_replace(Some(mode));
            }
            (Err(_), Some(before)) => {
                chosen.send_replace(before);
            }
            _ => {}
        }
        result
    }

    async fn plugin_command_target(
        &self,
        session: &str,
    ) -> Option<(
        atomcode_coding::RuntimeGeneration,
        atomcode_coding::CodingRuntimeHandle,
    )> {
        let (handle, _) = self.running_turn(session).await?;
        Some((
            atomcode_coding::RuntimeGeneration(handle.status().generation),
            handle,
        ))
    }

    /// The messages sent into the turn of `operation_id` while it runs.
    async fn steers(&self, operation_id: &str) -> Arc<chat_steer::ChatSteers> {
        match self.inner.read().await.operations.get(operation_id) {
            Some(operation) => operation.steers.clone(),
            // Nobody can address an operation that is gone.
            None => Arc::default(),
        }
    }

    /// The turn `session` is running, once its own message has been sent.
    async fn running_turn(
        &self,
        session: &str,
    ) -> Option<(
        atomcode_coding::CodingRuntimeHandle,
        Arc<chat_steer::ChatSteers>,
    )> {
        let (mut ready, cancelled, steers) = {
            let index = self.inner.read().await;
            let operation = index.operations.get(index.aliases.get(session)?)?;
            if operation.owner != ChatOwner::Turn
                || operation.stopped
                || operation.session_id.as_deref() != Some(session)
            {
                return None;
            }
            (
                operation.runtime.subscribe(),
                operation.cancellation.clone(),
                operation.steers.clone(),
            )
        };
        tokio::select! {
            biased;
            _ = cancelled.cancelled() => None,
            result = ready.wait_for(Option::is_some) => {
                let handle = result.ok()?.as_ref()?.clone();
                Some((handle, steers))
            }
        }
    }

    /// Mark and cooperatively cancel an operation addressed by either alias.
    async fn stop_alias(&self, alias: &str) -> bool {
        let cancellation = {
            let mut index = self.inner.write().await;
            let Some(operation_id) = index.aliases.get(alias).cloned() else {
                return false;
            };
            let Some(operation) = index.operations.get_mut(&operation_id) else {
                return false;
            };
            operation.stopped = true;
            operation.cancellation.clone()
        };
        cancellation.cancel();
        true
    }

    async fn was_stopped(&self, operation_id: &str) -> bool {
        self.inner
            .read()
            .await
            .operations
            .get(operation_id)
            .is_some_and(|operation| operation.stopped)
    }

    async fn session_id(&self, operation_id: &str) -> Option<String> {
        self.inner
            .read()
            .await
            .operations
            .get(operation_id)
            .and_then(|operation| operation.session_id.clone())
    }

    /// Remove only the exact operation that finished. A late cleanup from an
    /// older generation can never erase a replacement operation's aliases.
    async fn complete(&self, operation_id: &str) -> bool {
        let mut index = self.inner.write().await;
        let Some(operation) = index.operations.remove(operation_id) else {
            return false;
        };
        operation.finished.cancel();
        for alias in operation.aliases {
            if index
                .aliases
                .get(&alias)
                .is_some_and(|owner| owner == operation_id)
            {
                index.aliases.remove(&alias);
            }
        }
        // This is the only place an operation leaves the index, so it is the one
        // place the published turn state can fall back to "idle". No snapshot of
        // `operations.is_empty()` is taken here: `publish_turn_state` reads the
        // truth under its own lock, so a decision can never be made from a
        // snapshot another admission already invalidated.
        drop(index);
        self.publish_turn_state().await;
        true
    }

    async fn active_session_ids(&self) -> Vec<String> {
        let mut sessions: Vec<String> = self
            .inner
            .read()
            .await
            .operations
            .values()
            .filter(|operation| operation.owner == ChatOwner::Turn)
            .filter_map(|operation| operation.session_id.clone())
            .collect();
        sessions.sort();
        sessions.dedup();
        sessions
    }

    async fn has_active_operations(&self) -> bool {
        !self.inner.read().await.operations.is_empty()
    }

    /// Publish "a turn is running" / "the last turn ended" to the host hook.
    ///
    /// The registry state is re-read under [`Self::turn_published`] so the
    /// decision cannot be based on a snapshot another admission already
    /// invalidated, and the hook is called while that lock is held: the last
    /// call then always matches the state afterwards. It is deliberately **not**
    /// the index lock — host code must never run with that one held — and the
    /// hook must not re-enter this registry, or it would wait on the lock it is
    /// being called under.
    async fn publish_turn_state(&self) {
        let mut published = self.turn_published.lock().await;
        let active = !self.inner.read().await.operations.is_empty();
        if *published == active {
            return;
        }
        *published = active;
        fire_turn(active);
    }

    /// How many `/chat` turns are running right now.
    ///
    /// Reported by `/health` so the Android foreground notification can say
    /// whether the agent is working or idle instead of showing one static line
    /// forever. It is deliberately a count, not a list: the service needs a
    /// number, and operation details stay inside the daemon.
    async fn operations_count(&self) -> usize {
        self.inner.read().await.operations.len()
    }

    #[cfg(test)]
    async fn cancel_all(&self) {
        let cancellations: Vec<CancellationToken> = self
            .inner
            .read()
            .await
            .operations
            .values()
            .map(|operation| operation.cancellation.clone())
            .collect();
        for cancellation in cancellations {
            cancellation.cancel();
        }
    }
}

/// RAII guard that decrements `active_connections` on drop, ensuring the counter
/// is always decremented even if the SSE client disconnects abruptly (TCP RST).
struct SseConnectionGuard(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for SseConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Combined app state for Axum
#[derive(Clone)]
pub struct AppState {
    pub project: ProjectStateStore,
    pub(crate) terminals: workbench::Terminals,
    /// Admitted background chat operations and their session/request aliases.
    active_chats: ActiveChatRegistry,
    /// `/compact` runs of sessions without a live runtime, for `/chat/stop`.
    compactions: commands::RunningCompactions,
    /// In-flight OAuth login sessions (login_id -> entry)
    pub(crate) login_sessions: LoginSessionsStore,
    /// Serializes external OAuth attempt creation with capacity accounting.
    pub(crate) login_start_lock: Arc<Mutex<()>>,
    /// Process-unique generation for invalidating daemon-owned operation IDs.
    pub(crate) daemon_instance_id: Arc<str>,
    /// Shared telemetry handle (R1.4)
    pub telemetry: Arc<Telemetry>,
    /// Repo origin detected at daemon launch (R4.2)
    pub repo_origin: RepoOrigin,
    /// Sender to trigger graceful shutdown via POST /shutdown (R7.1, R7.2)
    pub shutdown_tx: watch::Sender<bool>,
    /// Timestamp (unix ms) of last non-health HTTP request — used for idle timeout
    pub last_activity: Arc<std::sync::atomic::AtomicI64>,
    /// Number of active SSE streaming connections (chat in progress)
    pub active_connections: Arc<std::sync::atomic::AtomicUsize>,
    /// 本地 webui 一次性 token 存储（Phase 1）
    pub webui_tokens: auth_token::WebuiTokenStore,
    /// 仅 webui 模式（启动时提供了 token store）强制 token 鉴权；
    /// 独立 daemon / VSCode 实例不强制，保持原行为。
    pub enforce_token: bool,
    /// App 远程访问模式的期望 user_id（来自二维码 token 前缀）。
    /// 非空时强制校验每条请求的 `X-Atom-User-Id` 头，与桌面端登录账号一致才放行。
    /// 空串表示不校验（未登录 / 非 app 模式）。
    pub app_user_id: String,
    /// webui 交互式权限：session_id -> decider response 发送端
    pub pending_permissions: permission_bridge::PermissionResponders,
    /// `/chat` structured user-input answers, keyed by (session_id, native request_id).
    pub pending_user_inputs: permission_bridge::UserInputResponders,
    /// server 绑定的地址 / 端口（供 /tunnel/status 报告远程可达性）。
    pub bind_host: String,
    pub bind_port: u16,
    /// This instance's port-scoped webui cookie name (`atomcode_webui_<port>`),
    /// resolved ONCE at construction from the actual bound port. Read it directly
    /// — never re-derive the name from the bare `WEBUI_COOKIE` const at a call
    /// site, or that site silently fails to authenticate (a sibling `/webui` on a
    /// different localhost port would shadow the shared-jar cookie). See
    /// [`auth_token::webui_cookie_name`].
    pub webui_cookie_name: String,
    /// CUE's provider cache, shared with the `/cue/complete` route. Keyed by a
    /// fingerprint of the credentials and endpoint, so a changed model or key
    /// rebuilds instead of reusing a stale provider.
    pub cue_providers: api_cue::CueProviders,
}

/// Get default working directory
fn default_working_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Initialize project state from config or default
/// Decide the initial working directory.
///
/// Precedence: an explicit launch-time override (if it exists) wins over the
/// configured `default_workdir` (if it exists), which wins over the process
/// cwd. The override exists so the in-process `atomcode webui` launcher can
/// pin the daemon to the directory the user actually ran the command from,
/// rather than inheriting a stale `default_workdir` (e.g. a leftover `/tmp`).
fn resolve_initial_working_dir(
    override_dir: Option<PathBuf>,
    config_default: Option<PathBuf>,
    cwd: PathBuf,
) -> PathBuf {
    if let Some(o) = override_dir {
        if o.exists() {
            return o;
        }
    }
    if let Some(d) = config_default {
        if d.exists() {
            return d;
        }
    }
    cwd
}

/// Fold the working directory to its true on-disk case so the webui footer and
/// newly-created sessions don't drift (e.g. a launcher passing `C:\users\danan`
/// for a dir the history recorded as `C:\Users\danan`).
///
/// Windows-only, and guarded: it adopts the canonical form ONLY when that form
/// maps to the SAME session bucket as the input. On Windows `hash_path` already
/// lowercases, so a pure case-fold never changes the bucket — but a junction /
/// symlink whose resolution WOULD change the bucket (and thus hide existing
/// sessions) is left untouched. Other platforms keep the path verbatim to avoid
/// symlink-resolution surprises and bucket orphaning (`hash_path` does not fold
/// case off Windows).
#[cfg(windows)]
pub(crate) fn normalize_working_dir_case(p: PathBuf) -> PathBuf {
    match std::fs::canonicalize(&p) {
        Ok(c) => {
            let c = atomcode_capabilities::pathnorm::strip_verbatim_path(&c);
            if hash_path(&c) == hash_path(&p) {
                c
            } else {
                p
            }
        }
        Err(_) => p,
    }
}

#[cfg(not(windows))]
pub(crate) fn normalize_working_dir_case(p: PathBuf) -> PathBuf {
    p
}

fn init_project_state(override_dir: Option<PathBuf>) -> ProjectState {
    let config_default = Config::load(&Config::default_path())
        .ok()
        .and_then(|c| c.default_workdir.map(PathBuf::from));
    // A TUI sharing its runtime via `/webui` / `/sync` registered its embedded binding in
    // THIS (in-process) daemon BEFORE the server started. Its working dir is the user's
    // ACTUAL directory, unlike the caller's `current_dir()` override (just where the
    // process launched). Prefer it so the webui footer + session list seed from the TUI's
    // project instead of the process cwd. `/cd` keeps `state.project` current afterward via
    // `live_set_working_dir`, so the read path (GET /project) stays authoritative.
    let embedded_dir = crate::native_live::embedded_binding().map(|binding| binding.working_dir);
    let path = normalize_working_dir_case(resolve_initial_working_dir(
        embedded_dir.or(override_dir),
        config_default,
        default_working_dir(),
    ));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "project".to_string());
    ProjectState {
        working_dir: path,
        previous_dir: None,
        recent_dirs: vec![],
        name,
    }
}
/// Artifact info for API response
#[derive(Debug, Serialize, Clone)]
pub struct ArtifactInfo {
    pub id: String,
    pub artifact_type: String, // "html", "svg", "mermaid", "code"
    pub title: Option<String>,
    pub language: Option<String>,
    pub content: String,
}

/// Tool call info for API response
#[derive(Debug, Serialize)]
pub struct ToolCallInfo {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub display: String,
}

/// The `+N -M` a successful `edit_file` result shows beside its file. A
/// history message carries no tool name (`name` is `None`); the edit's own
/// `Edited …` preamble is what tells it apart there.
pub(crate) fn edit_diff_stats(
    name: Option<&str>,
    content: &str,
    is_error: bool,
) -> Option<atomcode_capabilities::tools::edit::EditLineCounts> {
    if is_error || name.is_some_and(|name| name != "edit_file") {
        return None;
    }
    atomcode_capabilities::tools::edit::edit_line_counts(content)
}

/// Tool result info for API response
#[derive(Debug, Serialize)]
pub struct ToolResultInfo {
    pub call_id: String,
    pub success: bool,
    pub summary: String,
    pub line_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageData>,
    /// `+N -M` of a successful `edit_file` result; the summary keeps only its
    /// first line, so the diff it counts never reaches the client.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_stats: Option<atomcode_capabilities::tools::edit::EditLineCounts>,
}

/// Message info for API response
#[derive(Debug, Serialize)]
pub struct MessageInfo {
    /// Stable original user-event identity, present only for verified native projections.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_seq: Option<u64>,
    /// Verified user event's turn. Never inferred from message offsets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub task_spec_pinned: bool,
    /// Opt-in full history only. Never include provider signatures or signed blocks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    pub role: String,
    pub content: String,
    /// True when a `Role::User` message was injected by the agent/runtime rather
    /// than authored by the human. UI clients use this to avoid rendering
    /// internal reminders as user input bubbles.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synthetic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCallInfo>>,
    /// Tool result summary (for tool role messages)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<ToolResultInfo>,
    /// Artifacts detected in this message (code blocks, HTML files, etc.)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<Vec<ArtifactInfo>>,
    /// Attached images (base64) for MultiPart user messages — lets the webui
    /// re-render thumbnails when loading history.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<ImageData>>,
    /// Epoch milliseconds for the owning completed turn, projected from the native
    /// append-only transcript. A message sent into a running turn has its own time,
    /// and what was done before it ends at that time. Sessions predating transcript
    /// persistence leave this absent rather than fabricating a reconnect timestamp.
    /// `#[serde(default)]` keeps old daemons/clients interoperating when the field is
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<u64>,
}

/// Serializable image payload returned in session history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageData {
    pub media_type: String,
    pub data: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
}

impl From<atomcode_kernel::message::ImageContent> for ImageData {
    fn from(image: atomcode_kernel::message::ImageContent) -> Self {
        Self {
            media_type: image.media_type,
            data: image.data,
            missing: false,
        }
    }
}

impl ImageData {
    fn missing_placeholder() -> Self {
        Self {
            media_type: "image/png".to_string(),
            data: String::new(),
            missing: true,
        }
    }
}

/// Where a picture's caption, or the note that it could not be read, starts in `raw`:
/// a session keeps the language that wrote it, so both are looked for.
pub(crate) fn vision_marker_at(raw: &str) -> Option<usize> {
    [
        // i18n-exempt: markers kept in sessions, looked for and not shown
        "[图片内容（由",
        "[图片识别失败]",
        "[what is in the picture, read by ",
        "[the picture could not be read]",
    ]
    .iter()
    .filter_map(|marker| raw.find(marker))
    .min()
}

fn strip_vision_marker(raw: &str) -> (String, bool) {
    match vision_marker_at(raw) {
        Some(i) => (raw[..i].trim_end().to_string(), true),
        None => (raw.to_string(), false),
    }
}

impl MessageInfo {
    fn from_kernel(msg: &atomcode_kernel::message::Message) -> Self {
        use atomcode_kernel::message::Role;

        let role = match msg.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        };
        let tool_calls = (!msg.tool_calls.is_empty()).then(|| {
            msg.tool_calls
                .iter()
                .map(|call| ToolCallInfo {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    display: format_tool_args(&call.name, &call.arguments),
                })
                .collect()
        });
        let tool_result = (msg.role == Role::Tool).then(|| {
            let first_line = msg.text.lines().next().unwrap_or("");
            let summary = if first_line.len() > 100 {
                format!("{}...", first_line.chars().take(97).collect::<String>())
            } else {
                first_line.to_string()
            };
            ToolResultInfo {
                call_id: msg.tool_call_id.clone().unwrap_or_default(),
                success: !msg.is_error,
                summary,
                line_count: msg.text.lines().count(),
                images: msg.images.iter().cloned().map(ImageData::from).collect(),
                diff_stats: edit_diff_stats(None, &msg.text, msg.is_error),
            }
        });
        let artifacts = extract_artifacts_from_call_fields(
            msg.tool_calls
                .iter()
                .map(|call| (call.name.as_str(), call.arguments.as_str())),
        );
        // A user-interruption message is a lifecycle boundary, not user-facing
        // copy. Keep its provenance on the wire, but never expose the internal
        // continuation instruction.
        let user_interruption = msg.is_user_interruption();
        let mut content = if user_interruption {
            String::new()
        } else {
            msg.display_text().to_string()
        };
        let mut images = (!msg.images.is_empty()).then(|| {
            msg.images
                .iter()
                .map(|image| ImageData {
                    media_type: image.media_type.clone(),
                    data: image.data.clone(),
                    missing: false,
                })
                .collect()
        });
        if msg.role == Role::User {
            let (display, had_vision_marker) = strip_vision_marker(&content);
            if had_vision_marker {
                content = display;
                if images.is_none() {
                    images = Some(vec![ImageData::missing_placeholder()]);
                }
            }
        }
        Self {
            source_seq: None,
            turn_id: None,
            task_spec_pinned: false,
            reasoning: None,
            role: role.into(),
            content,
            synthetic: msg.synthetic,
            internal_origin: if msg.internal_origin.as_deref()
                == Some(atomcode_kernel::message::COMPACTION_RETAINED_MODEL_ORIGIN)
            {
                Some(atomcode_kernel::message::COMPACTION_RETAINED_ORIGIN.into())
            } else if user_interruption {
                Some(atomcode_kernel::message::USER_INTERRUPTION_ORIGIN.to_string())
            } else {
                msg.internal_origin.clone()
            },
            tool_calls,
            tool_result,
            artifacts,
            images,
            created_at: None,
        }
    }
}

fn extract_artifacts_from_call_fields<'a>(
    tool_calls: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<Vec<ArtifactInfo>> {
    let mut artifacts = Vec::new();

    for (name, arguments) in tool_calls {
        if name == "create_file" || name == "edit_file" {
            // Parse arguments
            let args: serde_json::Value = match serde_json::from_str(arguments) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let path = match args.get("file_path").and_then(|v| v.as_str()) {
                Some(p) => p,
                None => continue,
            };

            let (artifact_type, language) = if path.ends_with(".html") || path.ends_with(".htm") {
                ("html", "html")
            } else if path.ends_with(".svg") {
                ("svg", "xml")
            } else if path.ends_with(".md") || path.ends_with(".markdown") {
                ("markdown", "markdown")
            } else if path.ends_with(".pptx") {
                ("pptx", "pptx")
            } else if path.ends_with(".docx") {
                ("docx", "docx")
            } else if path.ends_with(".xlsx") {
                ("xlsx", "xlsx")
            } else if path.ends_with(".pdf") {
                ("pdf", "pdf")
            } else {
                continue; // Skip other file types
            };

            // Get content from arguments (optional for binary files)
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            // Extract title from path
            let title = PathBuf::from(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string());

            artifacts.push(ArtifactInfo {
                id: format!("file-{}", artifacts.len() + 1),
                artifact_type: artifact_type.to_string(),
                title,
                language: Some(language.to_string()),
                content,
            });
        } else if name == "bash" {
            // Extract artifacts from bash commands that create files
            let args: serde_json::Value = match serde_json::from_str(arguments) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let command = match args.get("command").and_then(|v| v.as_str()) {
                Some(c) => c,
                None => continue,
            };

            // Look for file redirection ( > or >> ) to artifact file types
            if let Some(path) = extract_output_file_from_bash(command) {
                let (artifact_type, language) = if path.ends_with(".html") || path.ends_with(".htm")
                {
                    ("html", "html")
                } else if path.ends_with(".svg") {
                    ("svg", "xml")
                } else if path.ends_with(".md") || path.ends_with(".markdown") {
                    ("markdown", "markdown")
                } else if path.ends_with(".pptx") {
                    ("pptx", "pptx")
                } else if path.ends_with(".docx") {
                    ("docx", "docx")
                } else if path.ends_with(".xlsx") {
                    ("xlsx", "xlsx")
                } else if path.ends_with(".pdf") {
                    ("pdf", "pdf")
                } else {
                    continue;
                };

                let title = PathBuf::from(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string());

                artifacts.push(ArtifactInfo {
                    id: format!("file-{}", artifacts.len() + 1),
                    artifact_type: artifact_type.to_string(),
                    title,
                    language: Some(language.to_string()),
                    content: String::new(), // Content not available from bash
                });
            }
        }
    }

    if artifacts.is_empty() {
        None
    } else {
        Some(artifacts)
    }
}

/// Extract output file path from bash command (handles > and >> redirection, and quoted paths)
fn extract_output_file_from_bash(command: &str) -> Option<String> {
    // Artifact file extensions to look for
    let artifact_extensions = [
        ".html",
        ".htm",
        ".svg",
        ".md",
        ".markdown",
        ".pptx",
        ".docx",
        ".xlsx",
        ".pdf",
    ];

    // First, try to find > or >> redirection
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '>' {
            // Found redirection
            let append_mode = i + 1 < chars.len() && chars[i + 1] == '>';
            let start = if append_mode { i + 2 } else { i + 1 };

            // Skip whitespace
            let mut j = start;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }

            // Extract file path until whitespace or end
            let mut path_end = j;
            while path_end < chars.len()
                && !chars[path_end].is_whitespace()
                && chars[path_end] != ';'
                && chars[path_end] != '&'
            {
                path_end += 1;
            }

            if j < path_end {
                let path: String = chars[j..path_end].iter().collect();
                // Remove quotes if present
                let path = path.trim_matches(|c| c == '"' || c == '\'').to_string();
                if artifact_extensions.iter().any(|ext| path.ends_with(ext)) {
                    return Some(path);
                }
            }
        }
        i += 1;
    }

    // Look for quoted paths with artifact extensions
    // Pattern: 'path.pptx' or "path.docx"
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut quote_start = 0usize;
    let chars: Vec<char> = command.chars().collect();

    for (idx, &ch) in chars.iter().enumerate() {
        if ch == '\'' && !in_double_quote {
            if in_single_quote {
                // End of single-quoted string
                let path: String = chars[quote_start..idx].iter().collect();
                if artifact_extensions.iter().any(|ext| path.ends_with(ext)) {
                    return Some(path);
                }
                in_single_quote = false;
            } else {
                in_single_quote = true;
                quote_start = idx + 1;
            }
        } else if ch == '"' && !in_single_quote {
            if in_double_quote {
                // End of double-quoted string
                let path: String = chars[quote_start..idx].iter().collect();
                if artifact_extensions.iter().any(|ext| path.ends_with(ext)) {
                    return Some(path);
                }
                in_double_quote = false;
            } else {
                in_double_quote = true;
                quote_start = idx + 1;
            }
        }
    }

    None
}

/// Format tool arguments for display (CLI style)
fn format_tool_args(tool_name: &str, args_json: &str) -> String {
    let args: serde_json::Value = match serde_json::from_str(args_json) {
        Ok(v) => v,
        Err(_) => return String::new(),
    };

    match tool_name {
        "read_file" => {
            let path = args.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            let short = short_path(path);
            let mut s = short;
            if let Some(offset) = args.get("offset").and_then(|v| v.as_u64()) {
                if let Some(limit) = args.get("limit").and_then(|v| v.as_u64()) {
                    s.push_str(&format!(" L{}-{}", offset, offset + limit));
                }
            }
            s
        }
        "create_file" => {
            let path = args.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            let size = args
                .get("content")
                .and_then(|v| v.as_str())
                .map(|s| s.len())
                .unwrap_or(0);
            format!("{} ({} bytes)", short_path(path), size)
        }
        "edit_file" => {
            let path = args.get("file_path").and_then(|v| v.as_str()).unwrap_or("");
            short_path(path)
        }
        "bash" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            if cmd.chars().count() > 80 {
                format!("`{}...`", cmd.chars().take(77).collect::<String>())
            } else {
                format!("`{}`", cmd)
            }
        }
        "list_directory" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            short_path(path)
        }
        "grep" => {
            let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            format!("\"{}\" in {}", pattern, short_path(path))
        }
        "glob" => {
            let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            format!("\"{}\"", pattern)
        }
        "web_search" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            format!("\"{}\"", query)
        }
        "web_fetch" => {
            let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
            url.to_string()
        }
        _ => {
            if let Some(obj) = args.as_object() {
                obj.iter()
                    .map(|(k, v)| {
                        let val = match v {
                            serde_json::Value::String(s) if s.chars().count() > 30 => {
                                format!("{}...", s.chars().take(27).collect::<String>())
                            }
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        format!("{}={}", k, val)
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                String::new()
            }
        }
    }
}

fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.rsplitn(3, '/').collect();
    match parts.len() {
        0 | 1 => path.to_string(),
        2 => format!("{}/{}", parts[1], parts[0]),
        _ => format!(".../{}/{}", parts[1], parts[0]),
    }
}

fn cors_layer() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(is_loopback_origin))
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers([header::CONTENT_TYPE])
}

/// Tell the browser not to send this URL to anyone else.
///
/// The webui is reached through a `?token=` query string, and the page's own
/// sub-resource requests would otherwise carry the full URL — token included —
/// in their `Referer` header. The token is the full control of `/config`
/// (provider API keys), `/fs/*`, `/chat` and `/packages/install`, so it must
/// not travel to a third origin.
///
/// The handoff itself already strips the query string (see
/// [`serve_webui_index`]) and hands the token over in a `HttpOnly; SameSite=Strict`
/// cookie; this is the belt to its braces, for the paths that do not go through
/// the handoff.
async fn no_referrer(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert("Referrer-Policy", "no-referrer".parse().unwrap());
    response
}

/// Middleware that updates `last_activity` timestamp on every request except
/// GET /health and POST /shutdown (these should not prevent idle timeout).
async fn activity_tracker_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let skip = (req.method() == Method::GET && req.uri().path() == "/health")
        || (req.method() == Method::POST && req.uri().path() == "/shutdown");

    if !skip {
        if let Some(activity) = req.extensions().get::<Arc<std::sync::atomic::AtomicI64>>() {
            activity.store(now_unix_ms(), std::sync::atomic::Ordering::Relaxed);
        }
    }

    // Resolve client mode from X-AtomCode-Client header
    let client_mode = req
        .headers()
        .get("x-atomcode-client")
        .and_then(|v| v.to_str().ok())
        .map(resolve_client_mode)
        .unwrap_or(SessionMode::Ide);
    let mut req = req;
    req.extensions_mut().insert(client_mode);

    next.run(req).await
}

/// Map X-AtomCode-Client header value to SessionMode.
/// Unknown values fall back to Ide.
fn resolve_client_mode(header: &str) -> SessionMode {
    match header {
        "channel" => SessionMode::Channel,
        "vscode" => SessionMode::Vscode,
        "jetbrains" => SessionMode::Jetbrains,
        "webui" => SessionMode::Webui,
        "atomcode-air" => SessionMode::AtomcodeAir,
        _ => SessionMode::Ide,
    }
}

/// CORS: reflect this server's **own** origin, not merely "some loopback port".
///
/// `SameSite=Strict` treats another port on `127.0.0.1` as the same site, so a
/// page served by any other local app is same-site with the daemon and its
/// requests carry our cookie. CORS alone only decides what such a page may
/// *read* — the request still happens, which is why [`same_origin_guard`]
/// refuses it outright. This predicate is the read half: answer with CORS
/// headers only when the origin is the origin that served the request.
fn is_loopback_origin(origin: &HeaderValue, request_parts: &RequestParts) -> bool {
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    if scheme != "http" && scheme != "https" {
        return false;
    }

    match request_authority(request_parts) {
        // A loopback request must come from its own origin: another port on
        // 127.0.0.1 is a different local page.
        Some(host) if is_loopback_authority(host) => same_authority(authority, host, scheme),
        // Off device (tunnel / LAN): a same-origin page needs no CORS at all, so
        // keep only the loopback allowance the webui relay relied on.
        _ => is_loopback_authority(authority),
    }
}

/// The authority this request was addressed to: `:authority` for HTTP/2, the
/// `Host` header for HTTP/1.1.
fn request_authority(parts: &RequestParts) -> Option<&str> {
    if let Some(authority) = parts.uri.authority() {
        return Some(authority.as_str());
    }
    parts
        .headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
}

/// Whether `origin` names the same host and port as `host`.
fn same_authority(origin: &str, host: &str, scheme: &str) -> bool {
    match (
        normalize_authority(origin, scheme),
        normalize_authority(host, scheme),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn normalize_authority(authority: &str, scheme: &str) -> Option<(String, u16)> {
    let (host, port) = split_authority(authority.trim());
    if host.is_empty() {
        return None;
    }
    let default = if scheme == "https" { 443 } else { 80 };
    let port = match port {
        Some(port) => port.parse().ok()?,
        None => default,
    };
    Some((host.to_ascii_lowercase(), port))
}

/// `host[:port]`, with `[v6]:port` handled before the plain split.
fn split_authority(authority: &str) -> (&str, Option<&str>) {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let after = &rest[end + 1..];
            return (&rest[..end], after.strip_prefix(':'));
        }
    }
    match authority.rsplit_once(':') {
        // Only a numeric tail is a port; bare `::1` has none.
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host, Some(port))
        }
        _ => (authority, None),
    }
}

/// Whether `origin` is the origin that addressed this request.
fn origin_matches_authority(origin: &str, host: &str) -> bool {
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    (scheme == "http" || scheme == "https") && same_authority(authority, host, scheme)
}

/// The relay forwards the browser Origin but addresses the daemon on loopback.
/// Trust only this running WebUI's published pairing origin. Require an explicit
/// bearer credential so a cross-site cookie can never authorize the exception.
/// The inner require_webui_token layer still validates it and rate-limits failures.
#[derive(Clone)]
struct RelayGuard {
    port: u16,
    tokens: auth_token::WebuiTokenStore,
}

impl RelayGuard {
    fn for_server(state: &AppState) -> Option<Self> {
        state.enforce_token.then(|| Self {
            port: state.bind_port,
            tokens: state.webui_tokens.clone(),
        })
    }
}

/// What [`same_origin_guard`] knows about the server it guards.
#[derive(Clone, Default)]
struct OriginGuard {
    relay: Option<RelayGuard>,
    /// No token stands between a request and the API, and only this machine is
    /// meant to reach it. The `Host` is then the one sign of a page on the web that
    /// had its own name resolve to this machine: to the browser such a page is
    /// same-origin, so its `Origin` matches.
    loopback_only: bool,
}

impl OriginGuard {
    fn for_server(state: &AppState) -> Self {
        // Behind a proxy that passes its own name on, the operator says so with the
        // same variable that allows the address to be reachable from outside.
        let opted_in = std::env::var(ALLOW_REMOTE_NO_AUTH_ENV)
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        Self {
            relay: RelayGuard::for_server(state),
            loopback_only: !state.enforce_token
                && !opted_in
                && is_loopback_authority(&state.bind_host),
        }
    }
}

fn active_relay_request(
    server: Option<&RelayGuard>,
    origin: &str,
    host: &str,
    headers: &axum::http::HeaderMap,
) -> bool {
    let Some(server) = server else {
        return false;
    };
    if normalize_authority(host, "http").map(|(_, p)| p) != Some(server.port)
        || auth_token::token_from_request_headers(headers).is_none()
    {
        return false;
    }
    let guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .filter(|h| {
            h.port == server.port
                && h.tokens.same_instance(&server.tokens)
                && !h.abort.is_finished()
        })
        .and_then(|h| h.relay_url.as_deref())
        .and_then(|url| reqwest::Url::parse(url).ok())
        .is_some_and(|url| {
            matches!(url.scheme(), "https" | "http") && url.origin().ascii_serialization() == origin
        })
}

/// Refuse a request that a **different** origin sent — GET included.
///
/// The CORS layer only decides what the browser may read: after the preflight it
/// still sends the request, and a page on another loopback port is same-site, so
/// the HttpOnly cookie rides along. This is the check that stops the effect —
/// and some GETs have effects of their own (the helper APK download, the
/// recording sweep, the package probe, the market fetch), so reads are not
/// exempt either. A same-origin page's plain GETs carry no `Origin` header at
/// all, and non-browser clients send none, so nothing legitimate is answered
/// here. Enforced for loopback hosts only: a tunnel may rewrite `Host`, and
/// remote access is already token-gated. A server without a token takes no other
/// host at all ([`OriginGuard::loopback_only`]).
///
/// The residual this does not cover: a no-cors subresource (`<img src=…>`)
/// carries no `Origin` either. `SameSite=Strict` confines that to same-site
/// (loopback) pages, and what those GETs can do is bounded — digest-verified
/// artifacts, best-effort sweeps. Closing it fully would mean per-route CSRF
/// tokens on reads, which the token+cookie handoff does not justify.
async fn same_origin_guard(
    axum::extract::State(server): axum::extract::State<OriginGuard>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if server.loopback_only {
        let authority = req.uri().authority().map(|a| a.as_str());
        let host = req.headers().get(header::HOST).map(|v| v.to_str());
        let named = host.into_iter().map(|v| v.unwrap_or_default());
        if authority
            .into_iter()
            .chain(named)
            .any(|host| !is_loopback_authority(host))
        {
            return (
                StatusCode::FORBIDDEN,
                t(Msg::WebRequestRefusedServerAnswersLocalhost),
            )
                .into_response();
        }
    }
    // OPTIONS is the preflight's business (CORS answers it); every other
    // method — GET included — is checked when it carries an `Origin`.
    if req.method() != Method::OPTIONS {
        let headers = req.headers();
        // Check both forms when present: an absolute URI must not mask a
        // loopback Host, and HTTP/2 can supply only :authority.
        let authority = req.uri().authority().map(|a| a.as_str());
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok());
        for host in [authority, host]
            .into_iter()
            .flatten()
            .filter(|h| is_loopback_authority(h))
        {
            let mut origins = headers.get_all(header::ORIGIN).iter();
            let allowed = match origins.next() {
                None => true,
                Some(value) => {
                    origins.next().is_none()
                        && value.to_str().is_ok_and(|origin| {
                            origin_matches_authority(origin, host)
                                || active_relay_request(
                                    server.relay.as_ref(),
                                    origin,
                                    host,
                                    headers,
                                )
                        })
                }
            };
            if !allowed {
                return (
                    StatusCode::FORBIDDEN,
                    t(Msg::WebCrossOriginRequestRefusedOriginServer),
                )
                    .into_response();
            }
        }
    }
    next.run(req).await
}

fn is_loopback_authority(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix("[::1]") {
        return rest.is_empty() || rest.starts_with(':');
    }
    // Bare IPv6 loopback (`--host ::1`, no brackets/port). The `split(':')` below
    // treats the IPv6 separators as a host:port boundary and yields "", so match
    // it explicitly — otherwise a legit loopback bind is classified as remote.
    if authority == "::1" {
        return true;
    }

    let host = authority.split(':').next().unwrap_or(authority);
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// Env var an operator sets to acknowledge that an unauthenticated daemon bound
/// to a remote-reachable address is intentional AND network-isolated.
pub(crate) const ALLOW_REMOTE_NO_AUTH_ENV: &str = "ATOMCODE_DANGEROUSLY_ALLOW_REMOTE_NO_AUTH";

/// Verdict for the "unauthenticated + remotely reachable" startup guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteNoAuthGuard {
    /// Safe combination — proceed silently (auth enforced, or loopback-only).
    Safe,
    /// Dangerous combination, but the operator explicitly opted in — proceed
    /// with a loud runtime warning.
    AllowedWithWarning,
    /// Dangerous combination with no opt-in — refuse to start (fail closed).
    Refuse,
}

/// Fail-closed guard against the cross-tenant footgun: an UNAUTHENTICATED daemon
/// (`--no-auth`, i.e. `enforce_token == false`) bound to a NON-loopback address
/// (`0.0.0.0` / a routable IP) exposes the full agent-control + `/fs/*` +
/// `/config` (API keys) surface to anyone who can reach the port — e.g. sibling
/// pods in a shared cluster. Only that exact combination is gated; a
/// token-enforcing daemon, or a loopback-only bind, is always `Safe`. An
/// operator with real network isolation opts back in via
/// [`ALLOW_REMOTE_NO_AUTH_ENV`] (`=1`/`true`), which downgrades to a warning.
fn evaluate_remote_no_auth_guard(
    enforce_token: bool,
    bind_host: &str,
    allow_override: Option<&str>,
) -> RemoteNoAuthGuard {
    if enforce_token || is_loopback_authority(bind_host) {
        return RemoteNoAuthGuard::Safe;
    }
    let opted_in = matches!(allow_override, Some(v) if v == "1" || v.eq_ignore_ascii_case("true"));
    if opted_in {
        RemoteNoAuthGuard::AllowedWithWarning
    } else {
        RemoteNoAuthGuard::Refuse
    }
}

/// The address the guard should judge — the prebound listener's REAL `local_addr`
/// when present (authoritative over the `host` string, which is a config/display
/// value that could diverge from the actual socket), else the `host` string.
fn effective_bind_host(host: &str, prebound: Option<&tokio::net::TcpListener>) -> String {
    prebound
        .and_then(|l| l.local_addr().ok())
        .map(|addr| addr.ip().to_string())
        .unwrap_or_else(|| host.to_string())
}

/// Refuse-to-start message for the unauthenticated-remote guard. `bound` is the
/// address that triggered it (see [`effective_bind_host`]).
fn remote_no_auth_refuse_message(bound: &str) -> String {
    t(Msg::DaemonRemoteNoAuthRefused {
        bound,
        env: ALLOW_REMOTE_NO_AUTH_ENV,
    })
    .into_owned()
}

/// Loud runtime warning when the operator opted in to unauthenticated-remote.
fn remote_no_auth_warn_message(bound: &str) -> String {
    t(Msg::WebSecurityStartingUnauthenticatedAuthFullAgent {
        bound: &bound.to_string(),
        allow_remote_no_auth_env: &ALLOW_REMOTE_NO_AUTH_ENV.to_string(),
    })
    .into_owned()
}

/// Whether this client can receive interactive approval prompts.
/// Token-protected webui mode is always interactive. Local known clients are
/// also allowed on loopback because their UI can answer `/chat/permission`.
fn client_interactive_permission(
    client_mode: SessionMode,
    enforce_token: bool,
    bind_host: &str,
) -> bool {
    enforce_token
        || (matches!(
            client_mode,
            SessionMode::Channel
                | SessionMode::Webui
                | SessionMode::Vscode
                | SessionMode::Jetbrains
        ) && is_loopback_authority(bind_host))
}

/// Whether this client can receive structured user-input questions.
/// Same trust conditions as `client_interactive_permission`, but only the
/// WebUI and VS Code clients implement the typed `/chat/user-input` answer
/// endpoint, so other modes degrade to a `Value::Null` answer instead.
fn client_interactive_user_input(
    client_mode: SessionMode,
    enforce_token: bool,
    bind_host: &str,
) -> bool {
    matches!(client_mode, SessionMode::Webui | SessionMode::Vscode)
        && client_interactive_permission(client_mode, enforce_token, bind_host)
}

/// Whether a `/chat` request gets a structured user-input responder.
///
/// The WebUI always implements the answer endpoint. A VS Code client must
/// additionally declare the capability on the request — older extensions omit
/// it, and they must degrade to the immediate `Value::Null` answer instead of
/// idling out the fallback timeout on every question.
fn chat_user_input_interactive(
    client_mode: SessionMode,
    enforce_token: bool,
    bind_host: &str,
    declared: Option<bool>,
) -> bool {
    client_interactive_user_input(client_mode, enforce_token, bind_host)
        && (matches!(client_mode, SessionMode::Webui) || declared == Some(true))
}

fn effective_chat_approval_mode(
    request_mode: Option<crate::approval_mode::ApprovalMode>,
) -> crate::approval_mode::ApprovalMode {
    request_mode.unwrap_or_else(live_api::live_current_approval_mode)
}

fn approval_mode_requires_responder(mode: crate::approval_mode::ApprovalMode) -> bool {
    matches!(
        mode,
        crate::approval_mode::ApprovalMode::Build | crate::approval_mode::ApprovalMode::AcceptEdits
    )
}

/// Map a working directory to its physical session-bucket name.
///
/// Delegates to the native store so API project ids and physical buckets stay
/// byte-for-byte identical.
pub(crate) fn hash_path(path: &std::path::Path) -> String {
    NativeSessionManager::project_hash(path, &atomcode_coding::config::product_dirs_from_env())
}

fn response_project_hash(path: &std::path::Path) -> String {
    hash_path(path)
}

/// List all projects (scans sessions directory)
fn list_projects() -> std::io::Result<Vec<ProjectInfo>> {
    let root =
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
    let scan = catalog_scan_in_root(&root)?;
    let active = active_catalog_location(&scan.entries);
    Ok(projects_from_catalog(&root, scan.entries, active.as_ref()))
}

fn projects_from_catalog(
    root: &std::path::Path,
    entries: Vec<atomcode_capabilities::session::CatalogEntry>,
    active: Option<&atomcode_capabilities::session::CatalogLocation>,
) -> Vec<ProjectInfo> {
    let (entries, _) = visible_catalog_entries(root, entries, active);
    let mut by_project = std::collections::BTreeMap::<String, ProjectInfo>::new();
    for entry in entries {
        // A project is counted by what its session list shows.
        let created_at = u64::try_from(entry.created_at_ms.max(0)).unwrap_or(0) / 1_000;
        let updated_at = u64::try_from(entry.updated_at_ms.max(0)).unwrap_or(0) / 1_000;
        let project = by_project
            .entry(entry.project_bucket.clone())
            .or_insert_with(|| ProjectInfo {
                hash: entry.project_bucket.clone(),
                name: entry
                    .working_dir
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "unknown".into()),
                working_dir: entry.working_dir.clone(),
                description: None,
                session_count: 0,
                created_at,
                last_updated: updated_at,
            });
        project.session_count += 1;
        project.created_at = project.created_at.min(created_at);
        project.last_updated = project.last_updated.max(updated_at);
    }
    let mut projects: Vec<_> = by_project.into_values().collect();
    projects.sort_by(|a, b| b.last_updated.cmp(&a.last_updated));
    projects
}

/// Session metadata with project hash for cross-project listing
#[derive(Debug, Serialize)]
pub struct SessionMetaWithProject {
    pub project_hash: String,
    #[serde(flatten)]
    pub meta: SessionSummary,
}

/// Daemon/API listing DTO. Its wire shape intentionally matches the retired
/// core `SessionMeta`, but it is sourced directly from the native catalog.
#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub name: String,
    pub working_dir: PathBuf,
    pub created_at: u64,
    pub updated_at: u64,
    pub message_count: usize,
    #[serde(default)]
    pub file_size: u64,
    pub working_directory_available: bool,
    pub scheduled: bool,
    /// What a runtime holding the session — a TUI, this daemon — is doing with
    /// it. Absent when nobody holds it, and outside the per-project listing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<atomcode_capabilities::session::SessionActivity>,
    /// Held by this daemon's own runtime, so a live page can switch to it as
    /// it is ([`native_live::opens_in_place`]). Only said of a held session.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub opens_in_place: bool,
    /// Held by the embedded terminal, on screen or in a background slot: a page
    /// the terminal follows can bring it to the terminal's front.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub in_terminal: bool,
    /// A turn ended and nobody has looked at the session since.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}

fn catalog_scan_in_root(
    root: &std::path::Path,
) -> std::io::Result<atomcode_capabilities::session::CatalogScan> {
    let scan = atomcode_capabilities::session::SessionManager::scan_catalog(root);
    warn_catalog_diagnostics(&scan.diagnostics);
    Ok(scan)
}

/// Each skipped catalog entry, logged once per process.
///
/// The web UI refreshes the session list every few seconds, and a stale file on
/// disk is the same stale file on every refresh. Logging all of them each time
/// put ~30,000 identical warnings into one minute of log, burying anything new.
/// A problem not seen before is still reported the moment it appears.
///
/// The per-call detail is also capped: a large history with orphaned sidecars or
/// corrupt legacy files can produce THOUSANDS of *distinct* diagnostics on the
/// first scan, and each `tracing::warn!` is a synchronous write to the log file —
/// that alone was a measurable chunk of `-c`/resume startup. A bounded sample is
/// logged, then one summary line.
pub(crate) fn warn_catalog_diagnostics(
    diagnostics: &[atomcode_capabilities::session::CatalogDiagnostic],
) {
    static REPORTED: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashSet<(PathBuf, String)>>,
    > = std::sync::OnceLock::new();
    let mut reported = REPORTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fresh = first_reports(&mut reported, diagnostics);
    const MAX_DETAIL: usize = 20;
    for diagnostic in fresh.iter().take(MAX_DETAIL) {
        tracing::warn!(
            path = %diagnostic.path.display(),
            kind = ?diagnostic.kind,
            message = %diagnostic.message,
            "session catalog entry was skipped"
        );
    }
    if fresh.len() > MAX_DETAIL {
        tracing::warn!(
            skipped = fresh.len(),
            shown = MAX_DETAIL,
            "session catalog skipped {} entries ({} shown above)",
            fresh.len(),
            MAX_DETAIL,
        );
    }
}

/// The diagnostics in `diagnostics` that `reported` has not seen, recording them.
fn first_reports<'a>(
    reported: &mut std::collections::HashSet<(PathBuf, String)>,
    diagnostics: &'a [atomcode_capabilities::session::CatalogDiagnostic],
) -> Vec<&'a atomcode_capabilities::session::CatalogDiagnostic> {
    diagnostics
        .iter()
        .filter(|diagnostic| reported.insert((diagnostic.path.clone(), diagnostic.message.clone())))
        .collect()
}

#[cfg(test)]
mod catalog_diagnostic_log_tests {
    use super::first_reports;
    use atomcode_capabilities::session::{CatalogDiagnostic, CatalogDiagnosticKind};

    fn diagnostic(path: &str, message: &str) -> CatalogDiagnostic {
        CatalogDiagnostic {
            project_bucket: None,
            path: path.into(),
            kind: CatalogDiagnosticKind::InvalidId,
            message: message.into(),
        }
    }

    #[test]
    fn a_refresh_repeats_nothing_already_reported_but_a_new_problem_still_is() {
        let mut reported = Default::default();
        let first = [diagnostic("/s/a", "bad"), diagnostic("/s/b", "bad")];
        assert_eq!(first_reports(&mut reported, &first).len(), 2);
        assert!(
            first_reports(&mut reported, &first).is_empty(),
            "the same scan again reports nothing"
        );
        let later = [diagnostic("/s/a", "bad"), diagnostic("/s/c", "bad")];
        let new: Vec<_> = first_reports(&mut reported, &later)
            .into_iter()
            .map(|d| d.path.clone())
            .collect();
        assert_eq!(new, vec![std::path::PathBuf::from("/s/c")]);
    }
}

fn catalog_entry_to_session_summary(
    entry: &atomcode_capabilities::session::CatalogEntry,
    dirs: &WorkingDirs,
) -> SessionSummary {
    SessionSummary {
        id: entry.id.clone(),
        name: entry.name.clone(),
        working_dir: entry.working_dir.clone(),
        created_at: u64::try_from(entry.created_at_ms.max(0)).unwrap_or(0) / 1_000,
        updated_at: u64::try_from(entry.updated_at_ms.max(0)).unwrap_or(0) / 1_000,
        message_count: entry.message_count,
        file_size: 0,
        working_directory_available: dirs.available(entry),
        scheduled: entry.origin
            == atomcode_capabilities::session::manager::SessionOrigin::Scheduled,
        activity: None,
        opens_in_place: false,
        in_terminal: false,
        unread: false,
    }
}

fn catalog_entry_with_project(
    entry: &atomcode_capabilities::session::CatalogEntry,
    dirs: &WorkingDirs,
) -> SessionMetaWithProject {
    SessionMetaWithProject {
        project_hash: entry.project_bucket.clone(),
        meta: catalog_entry_to_session_summary(entry, dirs),
    }
}

fn active_catalog_location(
    entries: &[atomcode_capabilities::session::CatalogEntry],
) -> Option<atomcode_capabilities::session::CatalogLocation> {
    let binding = crate::native_live::binding().ok()?;
    resolve_active_catalog_location(entries, &binding.session_id, &binding.working_dir)
}

fn resolve_active_catalog_location(
    entries: &[atomcode_capabilities::session::CatalogEntry],
    session_id: &str,
    working_dir: &std::path::Path,
) -> Option<atomcode_capabilities::session::CatalogLocation> {
    let working_dir_key = atomcode_capabilities::pathnorm::path_case_key(working_dir);
    let mut matches = entries.iter().filter(|entry| {
        entry.id == session_id
            && atomcode_capabilities::pathnorm::path_case_key(&entry.working_dir) == working_dir_key
    });
    let entry = matches.next()?;
    // A logical working directory is not a physical catalog identity: resumed
    // and imported sessions may live in a historical bucket. Fail closed on an
    // ambiguous duplicate instead of manufacturing a bucket from the cwd.
    if matches.next().is_some() {
        return None;
    }
    Some(atomcode_capabilities::session::CatalogLocation {
        id: entry.id.clone(),
        project_bucket: entry.project_bucket.clone(),
    })
}

fn binding_targets_catalog_location(
    entries: &[atomcode_capabilities::session::CatalogEntry],
    binding: &crate::live_hub::LiveBinding,
    project_bucket: &str,
    session_id: &str,
) -> bool {
    binding.session_id == session_id
        && resolve_active_catalog_location(entries, session_id, &binding.working_dir)
            .is_some_and(|location| location.project_bucket == project_bucket)
}

fn catalog_entry_is_visible(
    sessions_root: &std::path::Path,
    entry: &atomcode_capabilities::session::CatalogEntry,
    active: Option<&atomcode_capabilities::session::CatalogLocation>,
    dirs: &WorkingDirs,
) -> bool {
    if active.is_some_and(|location| {
        location.id == entry.id && location.project_bucket == entry.project_bucket
    }) {
        return true;
    }
    // Background work done for another conversation (a review): its result
    // went back there, and it is not listed beside it.
    if entry.delegated() {
        return false;
    }
    if crate::native_live::background_session_hidden(&entry.id) {
        return false;
    }
    if !dirs.available(entry) {
        return false;
    }
    if entry.has_conversation() {
        return true;
    }
    if entry.presence == atomcode_capabilities::session::CatalogPresence::LegacyOnly {
        return false;
    }
    NativeSessionManager::with_root(sessions_root.join(&entry.project_bucket))
        .has_valid_inflight_snapshot(&entry.id)
}

/// Every list and its project count use the same visibility and fork identity.
/// Also returns the working directories as they were asked about, once for all rows.
fn visible_catalog_entries(
    root: &std::path::Path,
    mut entries: Vec<atomcode_capabilities::session::CatalogEntry>,
    active: Option<&atomcode_capabilities::session::CatalogLocation>,
) -> (
    Vec<atomcode_capabilities::session::CatalogEntry>,
    WorkingDirs,
) {
    let dirs = WorkingDirs::of(&entries);
    entries.retain(|entry| catalog_entry_is_visible(root, entry, active, &dirs));
    NativeSessionManager::collapse_fork_lineages(&mut entries);
    (entries, dirs)
}

static SESSION_CATALOG_IO: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// Run bulk catalog scans off the async runtime and serialize them so queued
/// refreshes rescan after any durable placeholder-name repairs.
async fn run_session_catalog_io<T>(
    operation: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T>
where
    T: Send + 'static,
{
    let permit = SESSION_CATALOG_IO.acquire().await.map_err(|error| {
        std::io::Error::other(
            t(Msg::WebSessionCatalogCoordinatorClosed {
                error: &error.to_string(),
            })
            .into_owned(),
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    })
    .await
    .map_err(|error| {
        std::io::Error::other(
            t(Msg::WebSessionCatalogTaskFailed {
                error: &error.to_string(),
            })
            .into_owned(),
        )
    })?
}

/// List sessions for a project
fn list_sessions(project_hash: &str) -> std::io::Result<Vec<SessionSummary>> {
    let root =
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
    let entries = catalog_scan_in_root(&root)?.entries;
    let active = active_catalog_location(&entries);
    Ok(project_sessions(
        &root,
        entries,
        project_hash,
        active.as_ref(),
    ))
}

#[cfg(test)]
fn list_sessions_in_root(
    sessions_root: &std::path::Path,
    project_hash: &str,
    active: Option<&atomcode_capabilities::session::CatalogLocation>,
) -> std::io::Result<Vec<SessionSummary>> {
    let entries = catalog_scan_in_root(sessions_root)?.entries;
    Ok(project_sessions(
        sessions_root,
        entries,
        project_hash,
        active,
    ))
}

/// One project's rows, out of a scan of the whole catalog.
fn project_sessions(
    sessions_root: &std::path::Path,
    entries: Vec<atomcode_capabilities::session::CatalogEntry>,
    project_hash: &str,
    active: Option<&atomcode_capabilities::session::CatalogLocation>,
) -> Vec<SessionSummary> {
    let entries = entries
        .into_iter()
        .filter(|entry| entry.project_bucket == project_hash)
        .collect();
    let (mut entries, dirs) = visible_catalog_entries(sessions_root, entries, active);
    crate::legacy_convert::repair_catalog_names_for_display_in_root(sessions_root, &mut entries);
    let bucket = NativeSessionManager::with_root(sessions_root.join(project_hash));
    // One lease file each, whatever changed: a lock leaves no trace to go by.
    let activity = atomcode_capabilities::session::side_by_side(&entries, |entry| {
        session_activity(&bucket, &entry.id)
    });
    entries
        .iter()
        .zip(activity)
        .map(|(entry, activity)| SessionSummary {
            activity,
            opens_in_place: activity.is_some() && native_live::opens_in_place(&entry.id),
            in_terminal: activity.is_some() && native_live::terminal_holds(&entry.id),
            unread: bucket.is_unread(&entry.id),
            ..catalog_entry_to_session_summary(entry, &dirs)
        })
        .collect()
}

/// A listed session's activity. A probe that fails leaves the row unmarked
/// rather than failing the listing: the mark is a hint, the list is not.
fn session_activity(
    bucket: &NativeSessionManager,
    id: &str,
) -> Option<atomcode_capabilities::session::SessionActivity> {
    held_activity(bucket, id).unwrap_or_else(|error| {
        tracing::debug!(session = id, %error, "session activity probe failed");
        None
    })
}

/// What the log says, and for a session of this process also what its runtime
/// knows: a turn held up by an approval reads as merely running in the log.
fn held_activity(
    bucket: &NativeSessionManager,
    id: &str,
) -> atomcode_capabilities::session::SessionResult<
    Option<atomcode_capabilities::session::SessionActivity>,
> {
    use atomcode_capabilities::session::SessionActivity;
    Ok(match bucket.activity(id)? {
        Some(SessionActivity::Running) if native_live::waits_for_answer(id) => {
            Some(SessionActivity::Waiting)
        }
        activity => activity,
    })
}

/// List all sessions across all projects
fn list_all_sessions() -> std::io::Result<Vec<SessionMetaWithProject>> {
    let root =
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
    let entries = catalog_scan_in_root(&root)?.entries;
    let active = active_catalog_location(&entries);
    Ok(newest_sessions(&root, entries, active.as_ref()))
}

#[cfg(test)]
fn list_all_sessions_in_root(
    sessions_root: &std::path::Path,
    active: Option<&atomcode_capabilities::session::CatalogLocation>,
) -> std::io::Result<Vec<SessionMetaWithProject>> {
    let entries = catalog_scan_in_root(sessions_root)?.entries;
    Ok(newest_sessions(sessions_root, entries, active))
}

/// The newest rows of every project, out of a scan of the whole catalog.
fn newest_sessions(
    sessions_root: &std::path::Path,
    entries: Vec<atomcode_capabilities::session::CatalogEntry>,
    active: Option<&atomcode_capabilities::session::CatalogLocation>,
) -> Vec<SessionMetaWithProject> {
    let (mut entries, dirs) = visible_catalog_entries(sessions_root, entries, active);
    // Bound snapshot hydration to the same newest-50 surface the API returns.
    entries.truncate(50);
    crate::legacy_convert::repair_catalog_names_for_display_in_root(sessions_root, &mut entries);
    entries
        .iter()
        .map(|entry| {
            let mut row = catalog_entry_with_project(entry, &dirs);
            row.meta.unread =
                NativeSessionManager::with_root(sessions_root.join(&entry.project_bucket))
                    .is_unread(&entry.id);
            row
        })
        .collect()
}

/// Resolve a (possibly short) session id to its full record by scanning bucket
/// directory ENTRIES. The filename is `<id>.json`, so we match on the name and
/// parse only the ONE file that matches — cheap, and UNCAPPED (unlike
/// `/sessions`, which truncates to 50 across all projects and so can't locate an
/// older session). Prefers an exact id match; otherwise the most-recent prefix
/// match. `project_hash` is the physical bucket the file lives in.
///
/// Split from `resolve_session_by_id` so the scan can be unit-tested against a
/// temp root without touching the real sessions directory.
fn resolve_session_in_root(
    sessions_root: &std::path::Path,
    id_prefix: &str,
) -> atomcode_capabilities::session::SessionResult<Option<SessionMetaWithProject>> {
    if id_prefix.is_empty() {
        return Ok(None);
    }
    let scan = catalog_scan_in_root(sessions_root).map_err(|source| {
        atomcode_capabilities::session::SessionStoreError::Io {
            path: sessions_root.to_path_buf(),
            source,
        }
    })?;
    scan.find(id_prefix).map(|entry| {
        entry.map(|entry| catalog_entry_with_project(&entry, &WorkingDirs::of([&entry])))
    })
}

pub(crate) fn resolve_session_by_id(
    id_prefix: &str,
) -> atomcode_capabilities::session::SessionResult<Option<SessionMetaWithProject>> {
    resolve_session_in_root(
        &NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env()),
        id_prefix,
    )
}

// ============== HTTP Handlers ==============

/// Health check response
#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub version: &'static str,
    pub service: &'static str,
    pub binary_hash: &'static str,
    pub instance_id: String,
    /// Feature flags let newer clients fail gracefully against older daemons.
    pub capabilities: &'static [&'static str],
    /// `/chat` turns running right now, so a foreground notification can show
    /// work in progress rather than a single static line.
    pub active_chats: usize,
    /// Turns owned by the shared native live runtime. Waiting for approval or
    /// reconfiguration still counts as active and must keep a mobile host awake.
    pub active_live: usize,
    /// How the last finished turn ended, one entry per conversation, newest first
    /// (at most [`crate::turn_outcome::RECENT_LIMIT`]). A host says so in a
    /// notification instead of dropping straight back to "idle"; with more than one
    /// conversation it can name each of them. Empty until a turn finishes, and
    /// for any caller that has not proven the token — `/health` is public, but
    /// this field is conversation content (see [`turn_details_visible`]).
    pub last_turns: Vec<crate::turn_outcome::LastTurn>,
    /// Turns blocked on an approval answer right now.
    ///
    /// Distinct from `active_chats`/`active_live`, which say work is in progress.
    /// This says the work **cannot** progress until a person answers — the one
    /// state a phone has to announce, because the approval card lives in a screen
    /// nobody is looking at while the app is in the background.
    pub pending_approvals: usize,
}

fn binary_sha256(mut reader: impl std::io::Read) -> std::io::Result<String> {
    use std::fmt::Write;

    // Use the same accelerated SHA-256 as plugin bundle verification. Debug
    // executables in particular can be hundreds of megabytes.
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0u8; 16384];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => digest.update(&buffer[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let mut hex = String::with_capacity(64);
    for byte in digest.finish().as_ref() {
        write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(hex)
}

async fn executable_sha256() -> &'static str {
    static HASH: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    HASH.get_or_init(|| async {
        tokio::task::spawn_blocking(|| {
            std::env::current_exe()
                .and_then(std::fs::File::open)
                .and_then(binary_sha256)
        })
        .await
        .unwrap_or_else(|error| Err(std::io::Error::other(error)))
        .unwrap_or_else(|_| "unknown".to_string())
    })
    .await
}

#[test]
fn binary_hash_matches_the_whole_file_across_read_boundaries() {
    use sha2::{Digest, Sha256};

    let bytes = vec![0x5a; 128 * 1024 + 1];
    assert_eq!(
        binary_sha256(bytes.as_slice()).unwrap(),
        format!("{:x}", Sha256::digest(&bytes))
    );
}

/// GET /health - Health check endpoint
///
/// Public by contract (liveness probes and the Android discovery fingerprint
/// read it without credentials). The per-turn content summary is the one field
/// that is conversation content, so it rides only for a caller that proves it
/// holds the token — see [`turn_details_visible`].
async fn health(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        service: "atomcode-daemon",
        binary_hash: executable_sha256().await,
        instance_id: state.daemon_instance_id.to_string(),
        capabilities: &["goal", "session_scoped_live"],
        active_chats: state.active_chats.operations_count().await,
        active_live: crate::native_live::active_count(),
        last_turns: if turn_details_visible(&state, &headers) {
            crate::turn_outcome::recent_turns()
        } else {
            Vec::new()
        },
        // Two transports, two sources, both meaning the same thing: the runtime
        // has a request it cannot finish without a person. The live hub keeps the
        // requests the native runtime is blocked on; `/chat` keeps the sessions it
        // handed an approval to. Neither is "a decider exists".
        pending_approvals: crate::native_live::pending_count_of_kind(
            atomcode_capabilities::tools::APPROVAL_KIND,
        ) + state.pending_permissions.outstanding_count(),
    })
}

/// Whether this `/health` caller may see the per-turn content summary.
///
/// `/health` stays public — probes and the Android discovery fingerprint read
/// it without credentials — but `last_turns` carries excerpts of the
/// conversation, and a public endpoint must not hand those to whatever local
/// app (or LAN client, on an explicitly non-loopback bind) can reach the port.
/// The summary rides only for a caller that proves it holds the token: the same
/// proof the protected routes demand (Bearer header first, the port-scoped
/// handoff cookie after). A wrong or missing token is silently ignored — the
/// endpoint stays 200 for probes and broken clients, and it never consumes the
/// failure budget the protected routes track.
///
/// A daemon started with no token store (`--no-auth`) protects nothing else
/// either — the startup guardrail confines that mode to loopback — so its
/// summaries stay visible.
fn turn_details_visible(state: &AppState, headers: &axum::http::HeaderMap) -> bool {
    if !state.enforce_token {
        return true;
    }
    let token = auth_token::token_from_request_headers(headers).or_else(|| {
        auth_token::token_from_cookie(
            headers
                .get(axum::http::header::COOKIE)
                .and_then(|value| value.to_str().ok()),
            &state.webui_cookie_name,
        )
    });
    token.is_some_and(|tok| state.webui_tokens.is_valid(&tok))
}

/// Webui index route with one-time-token → HttpOnly-cookie handoff.
///
/// `/webui` opens `http://host:port/?token=<uuid>`. Serving index.html
/// straight from that URL would leave the token in the address bar and
/// browser history, where a malicious extension could read it off
/// `location.search` (CWE-598). Instead, when a valid `?token=` is
/// present we move it into an HttpOnly `atomcode_webui` cookie and 302 to
/// a token-less URL; the browser then loads the SPA cookie-only and every
/// same-origin API/SSE request carries the cookie automatically.
///
/// Non-token requests (the post-redirect load, SPA navigations, the
/// VSCode/standalone daemon where `enforce_token=false`) fall straight
/// through to the static asset server.
///
/// `Secure` is intentionally omitted: the webui is served over plain HTTP
/// on localhost/LAN, where a `Secure` cookie would never be sent.
/// `HttpOnly` (blocks JS/extension reads) + `SameSite=Strict` (blocks
/// cross-site sends) carry the protection.
async fn serve_webui_index(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> axum::response::Response {
    let uri = req.uri().clone();
    if state.enforce_token {
        let source = auth_token::request_source(&req);
        let now = std::time::Instant::now();
        if let Some(query) = uri.query() {
            if let Some(token) = first_query_value(query, "token") {
                if !token.is_empty() {
                    if state.webui_tokens.is_valid(&token) {
                        state.webui_tokens.note_auth_success(&source);
                        let rest = strip_query_key(query, "token");
                        let location = if rest.is_empty() {
                            "/".to_string()
                        } else {
                            format!("/?{rest}")
                        };
                        let cookie = format!(
                            "{}={}; Path=/; HttpOnly; SameSite=Strict",
                            state.webui_cookie_name, token
                        );
                        return axum::response::Response::builder()
                            .status(StatusCode::FOUND)
                            .header(header::LOCATION, location)
                            .header(header::SET_COOKIE, cookie)
                            .body(axum::body::Body::empty())
                            .map(IntoResponse::into_response)
                            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
                    }
                    if let Some(wait) = state.webui_tokens.auth_retry_after(&source, now) {
                        return auth_token::too_many_requests(wait);
                    }
                    if let Some(wait) = state.webui_tokens.note_auth_failure(&source, now) {
                        return auth_token::too_many_requests(wait);
                    }
                }
            }
        }
    }
    webui::serve_webui(uri, req.headers().clone()).await
}

/// First value for `key` in a raw `a=b&c=d` query string. Returns the raw
/// (still percent-encoded) value; the webui token is a hex UUID so no
/// decoding is needed.
fn first_query_value(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let mut it = pair.splitn(2, '=');
        match (it.next(), it.next()) {
            (Some(k), Some(v)) if k == key => Some(v.to_string()),
            _ => None,
        }
    })
}

/// Drop every `key=…` pair from a raw query string, preserving the rest
/// verbatim so `session` / `sync` survive the token-stripping redirect.
fn strip_query_key(query: &str, key: &str) -> String {
    query
        .split('&')
        .filter(|pair| pair.split('=').next().unwrap_or("") != key)
        .collect::<Vec<_>>()
        .join("&")
}

/// POST /shutdown - Trigger graceful shutdown via HTTP (R7.1, R7.2)
async fn shutdown_handler(State(state): State<AppState>) -> impl IntoResponse {
    state.shutdown_tx.send(true).ok();
    Json(serde_json::json!({"success": true}))
}

/// Current project state plus the physical session-bucket hash for the
/// working directory. The webui uses `project_hash` — NOT the mutable
/// `working_dir` string — to decide which sessions belong to this project,
/// so it must be the same hash the session store files them under.
#[derive(Debug, Serialize)]
struct ProjectStateResponse {
    working_dir: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_dir: Option<PathBuf>,
    recent_dirs: Vec<PathBuf>,
    name: String,
    project_hash: String,
    /// Whether runtime packages can run here at all. Only a host that ships
    /// their launcher (the Android app) can; elsewhere the page has nothing to
    /// offer and the webui does not show it.
    runtime_packages: bool,
}

/// GET /project - Get current project state
async fn get_project_state(State(state): State<AppState>) -> impl IntoResponse {
    let state = state.project.read().await;
    // Paths cross into the webui, so they must be display-form (forward
    // slashes) — the webui breadcrumb/concat logic assumes `/`.
    Json(ProjectStateResponse {
        working_dir: atomcode_capabilities::pathnorm::to_display(&state.working_dir).into(),
        previous_dir: state
            .previous_dir
            .as_ref()
            .map(|p| atomcode_capabilities::pathnorm::to_display(p).into()),
        recent_dirs: state
            .recent_dirs
            .iter()
            .map(|p| atomcode_capabilities::pathnorm::to_display(p).into())
            .collect(),
        name: state.name.clone(),
        project_hash: hash_path(&state.working_dir),
        runtime_packages: packages::launcher_available(),
    })
}

pub(crate) fn update_project_state(project: &mut ProjectState, new_path: &std::path::Path) {
    let new_path = atomcode_capabilities::pathnorm::strip_verbatim_path(new_path);
    let new_path = normalize_working_dir_case(new_path);
    let old_dir = project.working_dir.clone();
    if old_dir != new_path {
        project.previous_dir = Some(old_dir);
        project.working_dir = new_path.clone();
        project.name = new_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "project".to_string());

        let new_key = atomcode_capabilities::pathnorm::path_case_key(&new_path);
        project
            .recent_dirs
            .retain(|d| atomcode_capabilities::pathnorm::path_case_key(d) != new_key);
        project.recent_dirs.insert(0, new_path);
        project.recent_dirs.truncate(5);
    }
}

/// The /cd refusal shown to a remote client. `action` names what the client
/// actually asked for — with a session_id it is a session switch, without one
/// a plain directory change — so a directory change is never reported as a
/// failed session switch. A request during a turn is not a failure, and not
/// "deferred" either: nothing queues it, the client asks again afterwards.
fn format_navigation_rejection(error: &crate::live_hub::HubError, action: &str) -> String {
    let verdict = match error {
        crate::live_hub::HubError::ActiveTurn => t(Msg::WebNavigationNotApplied),
        _ => t(Msg::WebNavigationRejected),
    };
    let reason = error.to_string();
    t(Msg::WebNavigationRefused {
        action,
        verdict: &verdict,
        reason: &reason,
    })
    .into_owned()
}

#[cfg(test)]
mod navigation_rejection_tests {
    use super::*;

    #[test]
    fn cd_refusal_names_the_reason_not_the_variant() {
        use crate::live_hub::HubError;
        let rejected = format_navigation_rejection(
            &HubError::RuntimeRejected(
                "Session not found: the target session is no longer available.".into(),
            ),
            "Session switch",
        );
        assert_eq!(
            rejected,
            "Session switch rejected: Session not found: the target session is no longer available."
        );
        assert!(!rejected.contains("RuntimeRejected"));
        let busy = format_navigation_rejection(&HubError::ActiveTurn, "Session switch");
        assert!(busy.contains("not applied"), "{busy}");
    }

    #[test]
    fn plain_directory_change_is_not_labeled_as_session_switch() {
        use crate::live_hub::HubError;
        let busy = format_navigation_rejection(&HubError::ActiveTurn, "Directory change");
        assert!(busy.starts_with("Directory change not applied"), "{busy}");
        let unbound = format_navigation_rejection(&HubError::Unbound, "Directory change");
        assert!(!unbound.contains("Unbound"), "{unbound}");
        let generation = format_navigation_rejection(
            &HubError::RuntimeGenerationChanged {
                expected: 1,
                actual: 2,
            },
            "Directory change",
        );
        assert!(
            !generation.contains("RuntimeGenerationChanged"),
            "{generation}"
        );
    }
}

/// POST /cd - Change working directory (like /cd command)
async fn change_dir(
    State(state): State<AppState>,
    axum::Extension(client_mode): axum::Extension<SessionMode>,
    Json(req): Json<ChangeDirRequest>,
) -> impl IntoResponse {
    let state_clone = state.clone();
    daemon_scope(&state, None, client_mode, || async move {
        let state = state_clone;
        let mut project = state.project.write().await;

        // Handle "-" to go back to previous directory
        let new_path = if req.path == "-" {
            match &project.previous_dir {
                Some(prev) => prev.clone(),
                None => {
                    return Json(ChangeDirResponse {
                        session_id: None,
                        success: false,
                        message: t(Msg::WebPreviousDirectoryGoBack).into_owned(),
                        current_dir: project.working_dir.clone(),
                        project_hash: hash_path(&project.working_dir),
                    });
                }
            }
        } else {
            // Expand ~ and make absolute
            let expanded = if req.path.starts_with('~') {
                atomcode_config::util::real_home_dir()
                    .map(|h| {
                        h.join(
                            req.path
                                .strip_prefix('~')
                                .unwrap_or("")
                                .trim_start_matches('/'),
                        )
                    })
                    .unwrap_or_else(|| PathBuf::from(&req.path))
            } else {
                PathBuf::from(&req.path)
            };

            let resolved = if expanded.is_absolute() {
                expanded
            } else {
                project.working_dir.join(&expanded)
            };

            // Check if directory exists
            if !resolved.exists() {
                return Json(ChangeDirResponse {
                    session_id: None,
                    success: false,
                    message: t(Msg::WebDirectoryNotExist {
                        resolved: &resolved.display().to_string(),
                    })
                    .into_owned(),
                    current_dir: project.working_dir.clone(),
                    project_hash: hash_path(&project.working_dir),
                });
            }

            if !resolved.is_dir() {
                return Json(ChangeDirResponse {
                    session_id: None,
                    success: false,
                    message: t(Msg::WebDirectory {
                        resolved: &resolved.display().to_string(),
                    })
                    .into_owned(),
                    current_dir: project.working_dir.clone(),
                    project_hash: hash_path(&project.working_dir),
                });
            }

            resolved
        };

        // Strip any `\\?\` verbatim prefix before it reaches working_dir /
        // session cwd / hash, so a path that round-tripped through a
        // `canonicalize()`-based client still groups with the plain TUI form.
        let new_path = atomcode_capabilities::pathnorm::strip_verbatim_path(&new_path);
        // Fold case to the on-disk truth (Windows, bucket-safe) so a `/cd` with a
        // differently-cased path doesn't leave the footer/new sessions drifting.
        let mut new_path = normalize_working_dir_case(new_path);

        // When a native live runtime is attached, it is the working-directory
        // owner. Reject the HTTP mutation if the runtime cannot accept the same
        // transition; otherwise the UI state and the executing runtime diverge.
        let mut opened_session = None;
        if crate::native_live::binding().is_ok() {
            // One shared navigation operation, rather than changing cwd and
            // then trying to reacquire a session retained by the same owner.
            let transition =
                crate::native_live::navigate(new_path.clone(), req.session_id.clone()).await;
            match transition {
                Ok(changed) => {
                    new_path = changed.working_dir;
                    opened_session = changed.session_id;
                }
                Err(error) => {
                    // Name the action the client actually asked for, using the
                    // SAME criterion native_live::navigate applies — a
                    // blank session_id takes the directory-change path there,
                    // so it must not be labelled a session switch here either.
                    let action = if req
                        .session_id
                        .as_deref()
                        .is_some_and(|id| !id.trim().is_empty())
                    {
                        t(Msg::WebSessionSwitch)
                    } else {
                        t(Msg::WebDirectoryChange)
                    };
                    return Json(ChangeDirResponse {
                        session_id: None,
                        success: false,
                        message: format_navigation_rejection(&error, &action),
                        current_dir: project.working_dir.clone(),
                        project_hash: hash_path(&project.working_dir),
                    });
                }
            }
        }

        // Update state
        update_project_state(&mut project, &new_path);

        // Persist to config only when explicitly requested. The live in-memory
        // state above is always updated (so a webui switch survives refresh);
        // rewriting the configured default is gated behind `set_default`.
        if req.set_default {
            let _ = atomcode_config::ConfigStore::default_store().update(|config| {
                config.default_workdir = Some(new_path.to_string_lossy().to_string());
                Ok(())
            });
        }

        let hash = hash_path(&new_path);
        state.telemetry.track(Event::UseCommand {
            type_: "cd".into(),
            success: Some(true),
            error_kind: None,
            error_data: None,
        });

        // 同步 daemon 项目视图；已绑定 runtime 已在上方接受原生目录切换。
        crate::live_api::live_set_working_dir(new_path.clone());
        // MCP registry is loaded per-request based on working_dir, no need to reload here.

        Json(ChangeDirResponse {
            session_id: opened_session,
            success: true,
            message: t(Msg::WebChanged {
                new_path: &new_path.display().to_string(),
            })
            .into_owned(),
            current_dir: new_path,
            project_hash: hash,
        })
    })
    .await
}

/// GET /projects - List all projects (historical, from sessions directory)
async fn get_projects() -> impl IntoResponse {
    match run_session_catalog_io(|| {
        project_preferences::decorate(
            atomcode_coding::config::product_dirs_from_env().user(),
            list_projects()?,
        )
    })
    .await
    {
        Ok(projects) => Json(projects).into_response(),
        Err(e) => {
            let msg = t(Msg::WebFailedListProjects {
                error: &e.to_string(),
            })
            .into_owned();
            (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response()
        }
    }
}

/// Update catalog presentation only. No session or filesystem deletion occurs.
async fn patch_project(
    State(state): State<AppState>,
    Path(hash): Path<String>,
    Json(patch): Json<project_preferences::Patch>,
) -> axum::response::Response {
    if !valid_project_bucket(&hash) {
        return (
            StatusCode::BAD_REQUEST,
            t(Msg::WebInvalidWorkspaceIdentifier),
        )
            .into_response();
    }
    let current = state.project.read().await.working_dir.clone();
    match run_session_catalog_io(move || {
        let dir = list_projects()?
            .into_iter()
            .find(|p| p.hash == hash)
            .map(|p| p.working_dir)
            .or_else(|| (hash_path(&current) == hash).then_some(current));
        let root = atomcode_coding::config::product_dirs_from_env();
        if dir.is_none() && !project_preferences::read(root.user())?.contains_key(&hash) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                t(Msg::WebWorkspaceNotFound),
            ));
        }
        project_preferences::update(root.user(), &hash, patch, dir)
    })
    .await
    {
        Ok(pref) => Json(pref).into_response(),
        Err(error) => (
            if error.kind() == std::io::ErrorKind::NotFound {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            },
            t(Msg::WebFailedUpdateWorkspace {
                error: &error.to_string(),
            })
            .into_owned(),
        )
            .into_response(),
    }
}

async fn hide_project(
    State(state): State<AppState>,
    Path(hash): Path<String>,
) -> axum::response::Response {
    patch_project(
        State(state),
        Path(hash),
        Json(project_preferences::Patch {
            hidden: Some(true),
            pinned: None,
        }),
    )
    .await
}

/// GET /projects/:hash/sessions - List sessions for a project
async fn get_project_sessions(Path(hash): Path<String>) -> impl IntoResponse {
    match run_session_catalog_io(move || list_sessions(&hash)).await {
        Ok(sessions) => Json(sessions).into_response(),
        Err(e) => {
            let msg = t(Msg::WebFailedListSessions {
                error: &e.to_string(),
            })
            .into_owned();
            (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response()
        }
    }
}

/// GET /sessions/resolve/:id - Resolve a (short or full) session id to its full
/// record across all projects. Backs the webui's URL-restore, which carries
/// only a short id and must find which project bucket owns it without the
/// 50-session cap of `/sessions`.
async fn resolve_session(Path(id): Path<String>) -> impl IntoResponse {
    match resolve_session_by_id(&id) {
        Ok(Some(s)) => Json(s).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(t(Msg::WebSessionNotFound2))).into_response(),
        Err(atomcode_capabilities::session::SessionStoreError::AmbiguousId { query, matches }) => {
            let locations: Vec<String> = matches
                .iter()
                .map(|m| format!("{} (bucket {})", m.id, m.project_bucket))
                .collect();
            (
                StatusCode::CONFLICT,
                Json(
                    t(Msg::WebSessionQueryAmbiguousAcrossLocations {
                        query: &format!("{:?}", query),
                        count: &locations.len().to_string(),
                        places: &locations.join(", ").to_string(),
                    })
                    .into_owned(),
                ),
            )
                .into_response()
        }
        Err(e) => {
            let msg = t(Msg::WebFailedResolveSession {
                error: &e.to_string(),
            })
            .into_owned();
            (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response()
        }
    }
}

/// GET /sessions/by-working-dir?working_dir=/path - List sessions for an explicit working directory
async fn get_sessions_by_working_dir(
    Query(query): Query<SessionsByWorkingDirQuery>,
) -> impl IntoResponse {
    let hash = hash_path(&query.working_dir);
    let list_hash = hash.clone();
    match run_session_catalog_io(move || list_sessions(&list_hash)).await {
        Ok(sessions) => {
            let sessions: Vec<SessionMetaWithProject> = sessions
                .into_iter()
                .map(|meta| SessionMetaWithProject {
                    project_hash: hash.clone(),
                    meta,
                })
                .collect();
            Json(sessions).into_response()
        }
        Err(e) => {
            let msg = t(Msg::WebFailedListSessions {
                error: &e.to_string(),
            })
            .into_owned();
            (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response()
        }
    }
}

/// Read-only projection from the native event log. Missing/legacy data is
/// unknown, never a guessed zero. No counter is persisted beside the log.
pub(crate) fn context_summary_count(working_dir: &std::path::Path, id: &str) -> Option<u64> {
    let dirs = atomcode_coding::config::product_dirs_from_env();
    // A live cwd is not a storage identity: /cd can leave the log in its
    // original bucket. Check global ambiguity even when the new cwd happens
    // to contain a different session with the same ID.
    let root = NativeSessionManager::sessions_root(&dirs);
    let scan = NativeSessionManager::scan_catalog(&root);
    let matches: Vec<_> = scan.entries.iter().filter(|entry| entry.id == id).collect();
    if matches.len() > 1 {
        return None;
    }
    let manager = match matches.first() {
        Some(entry) => NativeSessionManager::with_root(root.join(&entry.project_bucket)),
        None => NativeSessionManager::for_project(working_dir, &dirs),
    };
    let events = manager.load_events(id).ok()?;
    Some(atomcode_kernel::session::context_summary_count(&events))
}

#[derive(Debug, Default, Deserialize)]
struct TodoSourcesQuery {
    source_seq: Option<u64>,
    batch_seq: Option<u64>,
    batch_index: Option<usize>,
    offset: Option<usize>,
    limit: Option<usize>,
}

fn todo_sources_view(
    hash: &str,
    id: &str,
    query: TodoSourcesQuery,
) -> Result<serde_json::Value, (StatusCode, String)> {
    use atomcode_capabilities::tools::todo_sources::{
        list_sources, read_source, source_plan, SourceSession,
    };
    let invalid =
        |message: std::borrow::Cow<'static, str>| (StatusCode::BAD_REQUEST, message.into_owned());
    if hash.len() != 16
        || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        || id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return Err(invalid(t(Msg::WebInvalidSessionIdentity)));
    }
    let root =
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
    let manager = NativeSessionManager::with_root(root.join(hash));
    let header = manager.read_event_header(id).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            t(Msg::WebNativeSessionNotFound).into(),
        )
    })?;
    // `parent` is the fork origin too (`SessionHeader.parent` = "the session
    // this one was forked from"), and a forked session is a normal session
    // whose todo sources must stay readable. Team members and delegated
    // children carry `member` / `label`; only those are refused.
    if header.member.is_some() || header.label.is_some() {
        return Err((
            StatusCode::FORBIDDEN,
            t(Msg::WebMemberSessionsNotIndependentlyReadable).into(),
        ));
    }
    let events = manager.load_events(id).map_err(|_| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            t(Msg::WebCannotReadNativeSessionEvents).into(),
        )
    })?;
    let plan = source_plan(&events);
    if let Some(seq) = query.source_seq {
        if query.batch_seq != plan.batch_seq
            || query.batch_index != Some(plan.batch_index)
            || !plan.source_seqs.contains(&seq)
        {
            return Err((
                StatusCode::CONFLICT,
                t(Msg::WebPlanSourceReferencesChangedReloadSource).into(),
            ));
        }
        let session = SourceSession {
            id: id.into(),
            events,
        };
        let page = read_source(
            &session,
            seq,
            query.offset.unwrap_or(0),
            query.limit.unwrap_or(4096),
        )
        .map_err(|error| invalid(error.into()))?;
        return Ok(
            serde_json::json!({"batch_seq":plan.batch_seq,"batch_index":plan.batch_index,"sources":[],"todos":[],"page":page}),
        );
    }
    let sources: Vec<_> = list_sources(&events, u64::MAX)
        .into_iter()
        .filter(|source| plan.source_seqs.contains(&source.seq))
        .collect();
    let todos: Vec<_> = plan
        .todos
        .iter()
        .map(|todo| {
            serde_json::json!({"content":todo.content,"status":match todo.status {
                atomcode_capabilities::tools::todo::TodoStatus::Pending=>"pending",
                atomcode_capabilities::tools::todo::TodoStatus::InProgress=>"in_progress",
                atomcode_capabilities::tools::todo::TodoStatus::Completed=>"completed",
            }})
        })
        .collect();
    Ok(
        serde_json::json!({"batch_seq":plan.batch_seq,"batch_index":plan.batch_index,"sources":sources,"todos":todos}),
    )
}

async fn get_todo_sources(
    Path((hash, id)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<TodoSourcesQuery>,
) -> impl IntoResponse {
    match tokio::task::spawn_blocking(move || todo_sources_view(&hash, &id, query)).await {
        Ok(Ok(view)) => Json(view).into_response(),
        Ok(Err((status, error))) => {
            (status, Json(serde_json::json!({"error":error}))).into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error":t(Msg::WebSourceReaderUnavailable)})),
        )
            .into_response(),
    }
}

/// GET /projects/:hash/sessions/:id/activity - What a runtime holding the
/// session is doing with it: `{"activity": "running" | "waiting" | "open" | null}`,
/// `opens_in_place` when that runtime is this daemon's own, and `in_terminal`
/// when it is the embedded terminal's.
///
/// One lease probe and a log tail, for a page watching a session another
/// process holds; the listing answers the same for every row at once.
async fn get_session_activity(Path((hash, id)): Path<(String, String)>) -> impl IntoResponse {
    if !valid_project_bucket(&hash) {
        return (StatusCode::BAD_REQUEST, Json(t(Msg::WebInvalidProject))).into_response();
    }
    let root =
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
    match run_session_catalog_io(move || {
        let bucket = NativeSessionManager::with_root(root.join(&hash));
        let activity = held_activity(&bucket, &id).map_err(std::io::Error::other)?;
        let opens_in_place = activity.is_some() && native_live::opens_in_place(&id);
        let in_terminal = activity.is_some() && native_live::terminal_holds(&id);
        Ok((activity, opens_in_place, in_terminal))
    })
    .await
    {
        Ok((activity, opens_in_place, in_terminal)) => Json(serde_json::json!({
            "activity": activity,
            "opens_in_place": opens_in_place,
            "in_terminal": in_terminal,
        }))
        .into_response(),
        Err(error) => {
            let msg = t(Msg::WebFailedReadSessionActivity {
                error: &error.to_string(),
            })
            .into_owned();
            (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response()
        }
    }
}

/// GET /projects/:hash/sessions/:id - Get session detail
#[derive(Default, serde::Deserialize)]
struct DisplayHistoryQuery {
    #[serde(default)]
    include_reasoning: bool,
    #[serde(default)]
    recent: bool,
    before: Option<String>,
    /// The `mark` of the answer the caller still has.
    known: Option<String>,
}

async fn get_session_detail(
    Path((hash, id)): Path<(String, String)>,
    Query(query): Query<DisplayHistoryQuery>,
) -> Response {
    match tokio::task::spawn_blocking(move || session_detail(&hash, &id, query)).await {
        Ok(response) => response,
        Err(error) => {
            let msg = t(Msg::WebFailedLoadSession {
                error: &error.to_string(),
            })
            .into_owned();
            (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response()
        }
    }
}

/// A page that follows a session another process runs asks for this every few seconds. The
/// log is read once for all of it, and not at all while nothing changed.
fn session_detail(hash: &str, id: &str, query: DisplayHistoryQuery) -> Response {
    let sessions =
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
    // Before the files are read: what changes meanwhile is asked for again.
    let mark = crate::legacy_convert::validate_project_bucket(hash)
        .ok()
        .and_then(|()| NativeSessionManager::with_root(sessions.join(hash)).stored_mark(id));
    if mark.is_some() && mark == query.known {
        return Json(serde_json::json!({ "unchanged": true })).into_response();
    }
    match crate::legacy_convert::load_catalog_session_in_project(hash, id) {
        Ok(Some((session, log))) => {
            let turn_timestamps = session_turn_timestamps(hash, id, log.as_deref());
            let storage = NativeSessionManager::with_root(sessions.join(hash));
            let mut messages = match merge_session_messages_for_display(
                &session,
                &turn_timestamps,
                &storage,
                log.as_deref(),
                query.include_reasoning && !query.recent && query.before.is_none(),
            ) {
                Ok(messages) => messages,
                Err(error) => {
                    let msg = t(Msg::WebFailedLoadSession {
                        error: &error.to_string(),
                    })
                    .into_owned();
                    return (StatusCode::NOT_FOUND, Json(msg)).into_response();
                }
            };
            let message_count = messages.len();
            let cursor = match query
                .before
                .as_deref()
                .map(serde_json::from_str::<display_history::Cursor>)
                .transpose()
            {
                Ok(c) => c,
                Err(_) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(t(Msg::WebInvalidHistoryCursor)),
                    )
                        .into_response()
                }
            };
            let history_seed = if query.recent && cursor.is_none() {
                display_history::state_seed(&messages)
            } else {
                Vec::new()
            };
            let history_older = if query.recent || cursor.is_some() {
                match display_history::window(
                    &format!("{hash}/{id}"),
                    &mut messages,
                    cursor.as_ref(),
                ) {
                    Ok(older) => older,
                    Err(error) => {
                        return (
                            StatusCode::CONFLICT,
                            Json(serde_json::json!({
                                "code": "history_changed", "error": error,
                            })),
                        )
                            .into_response()
                    }
                }
            } else {
                None
            };
            // Read the todo sidecar BEFORE moving fields out of `session` below.
            // (Survives compaction that drained the transcript's todowrite calls;
            // the stale marker check happens inside `read_todo_sidecar`.)
            let todos = read_todo_sidecar_for_detail(&session);
            let todo_state =
                atomcode_coding::session_todo_state(&session.snapshot, &storage, &session.meta.id);
            let detail = SessionDetail {
                history_seed,
                history_older,
                summary_count: log
                    .as_deref()
                    .map(atomcode_kernel::session::context_summary_count),
                mark,
                id: session.meta.id,
                name: session.meta.name,
                working_dir: PathBuf::from(session.meta.working_dir),
                created_at: u64::try_from(session.meta.created_at.max(0)).unwrap_or(0),
                updated_at: u64::try_from(session.meta.updated_at.max(0)).unwrap_or(0),
                message_count,
                messages,
                todos,
                todo_state,
            };
            Json(detail).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(t(Msg::WebSessionNotFound2))).into_response(),
        Err(e) => {
            let msg = t(Msg::WebFailedLoadSession {
                error: &e.to_string(),
            })
            .into_owned();
            (StatusCode::NOT_FOUND, Json(msg)).into_response()
        }
    }
}

/// The full, never-compacted per-turn trajectory of a session — the same ground
/// truth the `recall` tool reads (the native event log), turn-granular and UNAFFECTED by
/// compaction, so a UI can surface history the runtime snapshot dropped.
#[derive(serde::Serialize)]
struct SessionTranscript {
    session_id: String,
    turns: Vec<transcript_view::TranscriptTurn>,
}

/// GET /projects/:hash/sessions/:id/transcript - Full never-compacted per-turn
/// trajectory. READ-ONLY: it does not touch the runtime snapshot, compaction, or
/// what the model sees — it only exposes the transcript that is already written on
/// every turn. Serves the inline timeline detail and lightweight navigation index.
#[derive(Default, serde::Deserialize)]
struct TranscriptQuery {
    tool_call_id: Option<String>,
    turn_id: Option<u64>,
    turn_ids: Option<String>,
    #[serde(default)]
    summary: bool,
    #[serde(default)]
    detail: bool,
}

impl TranscriptQuery {
    fn selected_turns(&self) -> Result<Vec<u64>, std::borrow::Cow<'static, str>> {
        if self
            .tool_call_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || self.turn_ids.is_some() || self.turn_id.is_some())
        {
            return Err(t(Msg::WebSelectOneNonemptyCallIdSelect));
        }
        match (&self.turn_ids, self.turn_id) {
            (Some(_), Some(_)) => Err(t(Msg::WebUseTurnIdTurnIdsBoth)),
            (None, one) => Ok(one.into_iter().collect()),
            (Some(ids), None) => {
                let parsed = ids
                    .split(',')
                    .take(7)
                    .map(str::parse::<u64>)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| t(Msg::WebInvalidTurnIds))?;
                if parsed.is_empty() || parsed.len() > 6 {
                    return Err(t(Msg::WebSelectBetweenOneSixTurns));
                }
                Ok(parsed)
            }
        }
    }
}

#[cfg(test)]
mod transcript_query_tests {
    use super::TranscriptQuery;

    #[test]
    fn batches_are_bounded_and_do_not_silently_become_all_history() {
        let query = |ids: &str| TranscriptQuery {
            turn_ids: Some(ids.into()),
            ..Default::default()
        };
        assert_eq!(query("1,4,9").selected_turns().unwrap(), vec![1, 4, 9]);
        for invalid in ["", "1,", "oops", "1,2,3,4,5,6,7"] {
            assert!(query(invalid).selected_turns().is_err());
        }
        assert!(TranscriptQuery {
            turn_id: Some(1),
            ..query("2")
        }
        .selected_turns()
        .is_err());
        assert_eq!(
            TranscriptQuery {
                turn_id: Some(8),
                ..Default::default()
            }
            .selected_turns()
            .unwrap(),
            vec![8]
        );
        assert!(TranscriptQuery::default()
            .selected_turns()
            .unwrap()
            .is_empty());
    }
}

async fn get_session_transcript(
    Path((hash, id)): Path<(String, String)>,
    Query(query): Query<TranscriptQuery>,
) -> impl IntoResponse {
    let selected = match query.selected_turns() {
        Ok(selected) => selected,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(error)).into_response(),
    };
    // Gate on the session resolving, mirroring `get_session_detail`'s 404 semantics.
    match crate::legacy_convert::load_catalog_session_view_in_project(&hash, &id) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return (StatusCode::NOT_FOUND, Json(t(Msg::WebSessionNotFound2))).into_response()
        }
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(
                    t(Msg::WebFailedLoadSession {
                        error: &e.to_string(),
                    })
                    .into_owned(),
                ),
            )
                .into_response();
        }
    }
    let task_hash = hash.clone();
    let task_id = id.clone();
    let loaded = tokio::task::spawn_blocking(move || {
        let manager = NativeSessionManager::with_root(
            NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env())
                .join(&task_hash),
        );
        let mut turns = transcript_view::load(
            &manager,
            &task_id,
            &selected,
            query.tool_call_id.as_deref(),
            query.detail,
            !query.summary,
        )?;
        if query.summary {
            transcript_view::summarize(&mut turns);
        }
        Ok::<_, atomcode_capabilities::session::SessionStoreError>(turns)
    })
    .await;
    match loaded {
        Ok(Ok(turns)) => Json(SessionTranscript {
            session_id: id,
            turns,
        })
        .into_response(),
        Ok(Err(error)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(
                t(Msg::WebTranscriptUnavailable {
                    error: &error.to_string(),
                })
                .into_owned(),
            ),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(
                t(Msg::WebTranscriptTaskFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            ),
        )
            .into_response(),
    }
}

/// Display-only image sidecar: the ORIGINAL images of VL-preprocessed user messages.
///
/// When the active model lacks vision, the runtime's VL seam strips the image from the
/// conversation (only the text caption reaches the model + the persisted snapshot). The
/// image must NOT go back into the conversation — the kernel counts every stored image as
/// ~1600 tokens (`Message::estimate_tokens`) and the adapter would re-send it — so we
/// stash the originals HERE, out of band, and re-attach them for DISPLAY only on load.
/// Ordered: one entry per VL-preprocessed submission, matched to the VL-marker user
/// messages in order (each such submission produces exactly one).
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct ImageSidecar {
    #[serde(default)]
    pub sets: Vec<Vec<ImageData>>,
}

fn image_sidecar_path(working_dir: &std::path::Path, session_id: &str) -> PathBuf {
    atomcode_capabilities::session::SessionManager::for_project(
        working_dir,
        &atomcode_coding::config::product_dirs_from_env(),
    )
    .root()
    .join(format!("{session_id}.images.json"))
}

/// Append a VL-preprocessed message's ORIGINAL images to the session's display-only
/// sidecar. Best-effort: a failure just means the image later shows as the "missing"
/// placeholder — it never blocks the turn and never touches the model context.
pub(crate) fn append_display_images(
    working_dir: &std::path::Path,
    session_id: &str,
    images: Vec<ImageData>,
) {
    if images.is_empty() {
        return;
    }
    let path = image_sidecar_path(working_dir, session_id);
    let mut sidecar: ImageSidecar = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    sidecar.sets.push(images);
    if let Ok(bytes) = serde_json::to_vec(&sidecar) {
        let _ = std::fs::write(&path, bytes);
    }
}

/// Prefer exact native-event identity over the legacy ordinal image sidecar.
pub(crate) fn attach_native_display_images(
    info: &mut MessageInfo,
    manager: &NativeSessionManager,
    id: &str,
    raw: &str,
) {
    let Some(seq) = info.source_seq else { return };
    if info.role != "user"
        || info.images.as_ref().is_some_and(|images| {
            images
                .iter()
                .any(|image| !image.missing && !image.data.is_empty())
        })
    {
        return;
    }
    match manager.read_display_images(id, seq) {
        Ok(Some(saved)) if saved.matches(raw) => {
            info.images = Some(
                saved
                    .images
                    .into_iter()
                    .map(|image| ImageData {
                        media_type: image.media_type,
                        data: image.data,
                        missing: false,
                    })
                    .collect(),
            );
        }
        Err(error) => {
            tracing::warn!(session = id, source_seq = seq, %error, "display images unavailable")
        }
        _ => {}
    }
}

/// Re-attach display-only sidecar images to the VL-preprocessed user messages that
/// currently render the "missing image" placeholder, IN ORDER. Real (vision-model)
/// images and non-user messages are left untouched.
pub(crate) fn attach_display_images(
    messages: &mut [MessageInfo],
    working_dir: &std::path::Path,
    session_id: &str,
) {
    let sets = std::fs::read(image_sidecar_path(working_dir, session_id))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ImageSidecar>(&bytes).ok())
        .map(|sidecar| sidecar.sets)
        .unwrap_or_default();
    attach_image_sets(messages, sets);
}

/// Pure matcher (see [`attach_display_images`]): replace each VL-marker user message's
/// "missing image" placeholder with the next sidecar image set, IN ORDER. Real images and
/// non-user messages are left untouched.
fn attach_image_sets(messages: &mut [MessageInfo], sets: Vec<Vec<ImageData>>) {
    if sets.is_empty() {
        return;
    }
    let placeholders = messages
        .iter()
        .filter(|message| {
            message.role == "user"
                && message
                    .images
                    .as_ref()
                    .is_some_and(|images| images.iter().any(|image| image.missing))
        })
        .count();
    if placeholders != sets.len() {
        return;
    }
    let mut next = sets.into_iter();
    for message in messages.iter_mut() {
        let is_missing_placeholder = message.role == "user"
            && message
                .images
                .as_ref()
                .is_some_and(|imgs| imgs.iter().any(|img| img.missing));
        if is_missing_placeholder {
            if let Some(images) = next.next() {
                if !images.is_empty() {
                    message.images = Some(images);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TurnTimestamp {
    started_at: Option<u64>,
    completed_at: Option<u64>,
}

pub(crate) type TurnTimestamps = std::collections::BTreeMap<u64, TurnTimestamp>;

/// When each turn of a stored session ran: from its `log`, or beside a session that has
/// none.
pub(crate) fn session_turn_timestamps(
    project_hash: &str,
    session_id: &str,
    log: Option<&[atomcode_kernel::session::LoggedEvent]>,
) -> TurnTimestamps {
    let stored = match log {
        Some(events) => Ok(atomcode_capabilities::session::events::turn_timestamps(
            events,
        )),
        None => NativeSessionManager::with_root(
            NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env())
                .join(project_hash),
        )
        .load_transcript_timestamps(session_id),
    };
    match stored {
        Ok(timestamps) => timestamps
            .into_iter()
            .filter_map(|(turn_id, timestamp)| {
                let completed_at = timestamp
                    .completed_at
                    .and_then(|value| u64::try_from(value).ok())
                    .filter(|timestamp| *timestamp > 0);
                let started_at = timestamp
                    .started_at
                    .and_then(|value| u64::try_from(value).ok())
                    .filter(|value| *value > 0);
                Some((
                    turn_id,
                    TurnTimestamp {
                        started_at,
                        completed_at,
                    },
                ))
            })
            .collect(),
        Err(error) => {
            // Transcript is auxiliary. A damaged/missing timestamp source must not make
            // the authoritative native snapshot unavailable; omit the label instead.
            eprintln!(
                "{}",
                t(Msg::WebSessionDisplayTranscriptTimestampsUnavailable {
                    session_id: &session_id.to_string(),
                    error: &error.to_string()
                })
            );
            TurnTimestamps::new()
        }
    }
}

fn snapshot_message_timestamp(
    meta: &atomcode_capabilities::session::SessionMeta,
    message: &atomcode_kernel::message::Message,
    index: usize,
    turn_timestamps: &TurnTimestamps,
    source_turn: Option<u64>,
) -> Option<u64> {
    // Runtime positions may include a system prefix omitted on replay.
    if let Some(turn) = source_turn {
        return turn_timestamps.get(&turn)?.started_at;
    }
    let direct_turn_id = message
        .meta
        .as_ref()
        .map(|message_meta| message_meta.turn_id)
        .filter(|turn_id| *turn_id != 0);
    let positional_turn_id = meta
        .turn_stats
        .iter()
        .find(|stat| stat.position_valid && index < stat.after_message)
        .map(|stat| stat.turn_id)
        .filter(|turn_id| *turn_id != 0);
    let timestamp = direct_turn_id
        .or(positional_turn_id)
        .or_else(|| {
            // A new human message has no round meta and the current TurnStat is
            // not committed yet. Only associate it with a unique open log turn
            // beyond the valid completed prefix; never infer from wall time.
            if message.role != atomcode_kernel::message::Role::User
                || meta.turn_stats.iter().any(|stat| !stat.position_valid)
                || index
                    < meta
                        .turn_stats
                        .iter()
                        .map(|stat| stat.after_message)
                        .max()
                        .unwrap_or(0)
            {
                return None;
            }
            let mut open = turn_timestamps
                .iter()
                .filter(|(_, time)| time.started_at.is_some() && time.completed_at.is_none());
            let (turn, _) = open.next()?;
            open.next().is_none().then_some(*turn)
        })
        .and_then(|turn_id| turn_timestamps.get(&turn_id).copied())?;
    Some(match message.role {
        atomcode_kernel::message::Role::User => timestamp.started_at?,
        atomcode_kernel::message::Role::Assistant | atomcode_kernel::message::Role::Tool => {
            return timestamp.completed_at;
        }
        atomcode_kernel::message::Role::System => return None,
    })
}

pub(crate) fn attach_snapshot_message_timestamps(
    messages: &mut [MessageInfo],
    snapshot: &atomcode_kernel::message::SessionSnapshot,
    meta: &atomcode_capabilities::session::SessionMeta,
    turn_timestamps: &TurnTimestamps,
) {
    for (index, (info, message)) in messages
        .iter_mut()
        .zip(snapshot.messages.iter())
        .enumerate()
    {
        info.created_at =
            snapshot_message_timestamp(meta, message, index, turn_timestamps, info.turn_id);
    }
}

/// Read the persisted todo-list sidecar for a catalog session detail response.
/// `current_message_count` is the snapshot message count: the sidecar's own
/// `message_count` marker must be ≤ it, otherwise a rollback/undo truncated the
/// history and the stale list is discarded (vscode falls back to transcript
/// derivation). Returns an empty vec on absence / staleness / any error.
fn read_todo_sidecar_for_detail(
    session: &crate::legacy_convert::CatalogSessionView,
) -> Vec<atomcode_capabilities::session::manager::TodoSidecarItem> {
    let manager = atomcode_capabilities::session::SessionManager::for_project(
        std::path::Path::new(&session.meta.working_dir),
        &atomcode_coding::config::product_dirs_from_env(),
    );
    manager
        .read_todo_sidecar(&session.meta.id)
        .ok()
        .flatten()
        .map(|sidecar| sidecar.todos)
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UserSource {
    seq: u64,
    turn: u64,
    pinned: bool,
}

impl MessageInfo {
    fn attach_user_source(&mut self, source: Option<UserSource>) {
        if let Some(source) = source {
            self.source_seq = Some(source.seq);
            self.turn_id = Some(source.turn).filter(|id| *id != 0);
            self.task_spec_pinned = source.pinned;
        }
    }
}

/// What the session log knows of each message of a snapshot.
pub(crate) struct MessageSources {
    pub(crate) users: Vec<Option<UserSource>>,
    /// Set only where the turn's own clock is wrong: a message sent into a running
    /// turn was not sent when that turn started, and the work before it ended there.
    times: Vec<Option<u64>>,
}

impl MessageSources {
    fn unknown(messages: usize) -> Self {
        Self {
            users: vec![None; messages],
            times: vec![None; messages],
        }
    }

    pub(crate) fn attach_times(&self, messages: &mut [MessageInfo]) {
        for (info, time) in messages.iter_mut().zip(&self.times) {
            info.created_at = time.or(info.created_at);
        }
    }
}

/// Source IDs are derived from one native event projection. A snapshot that is
/// stale relative to that projection gets no IDs rather than guessed matches.
pub(crate) fn snapshot_spec_sources(
    snapshot: &atomcode_kernel::message::SessionSnapshot,
    working_dir: &std::path::Path,
    id: &str,
) -> MessageSources {
    let unknown = MessageSources::unknown(snapshot.messages.len());
    let root =
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
    let scan = NativeSessionManager::scan_catalog(&root);
    let entries: Vec<_> = scan.entries.iter().filter(|entry| entry.id == id).collect();
    if entries.len() > 1 {
        return unknown;
    }
    let manager = match entries.first() {
        Some(entry) => NativeSessionManager::with_root(root.join(&entry.project_bucket)),
        None => NativeSessionManager::for_project(
            working_dir,
            &atomcode_coding::config::product_dirs_from_env(),
        ),
    };
    let Ok(events) = manager.load_events(id) else {
        return unknown;
    };
    spec_sources_from_events(snapshot, &events)
}

fn spec_sources_from_events(
    snapshot: &atomcode_kernel::message::SessionSnapshot,
    events: &[atomcode_kernel::session::LoggedEvent],
) -> MessageSources {
    use atomcode_kernel::{
        message::Role,
        session::{retained_events, retention, Provenance, SessionEvent},
    };
    let mut result = MessageSources::unknown(snapshot.messages.len());
    let Some(traced) = display_history::traced_snapshot(snapshot, events) else {
        return result;
    };
    let mut originals = std::collections::BTreeMap::new();
    let mut turns = std::collections::BTreeMap::new();
    let mut begun = std::collections::BTreeMap::new();
    let mut ended = std::collections::BTreeSet::new();
    let mut joined = std::collections::BTreeMap::new();
    for logged in retained_events(events) {
        let turn = logged.event.turn();
        turns.insert(logged.seq, turn);
        match logged.event {
            SessionEvent::UserMessage { .. } => {
                originals.insert(logged.seq, turn);
                // A session kept by an older version has one time for all of a turn.
                if logged.at > *begun.entry(turn).or_insert(logged.at) {
                    joined.insert(logged.seq, logged.at);
                }
            }
            // A turn may begin without a message of its own.
            SessionEvent::AssistantMessage { .. } => {
                begun.entry(turn).or_insert(logged.at);
            }
            SessionEvent::TurnEnd { .. } => {
                ended.insert(turn);
            }
            _ => {}
        }
    }
    let pins = retention::active_sources(events);
    // Backwards: what was done before a message ended when that message came.
    let mut next = None;
    for (index, item) in traced.into_iter().rev() {
        let seq = item.source.seq();
        let user = match item.source {
            Provenance::Event(seq) => originals.get(&seq),
            _ => None,
        };
        if let Some(&turn) = user {
            let at = joined.get(&seq).copied();
            result.users[index] = Some(UserSource {
                seq,
                turn,
                pinned: pins.contains_key(&seq),
            });
            result.times[index] = at;
            next = at.filter(|_| ended.contains(&turn)).map(|at| (turn, at));
        } else if matches!(item.message.role, Role::Assistant | Role::Tool) {
            result.times[index] = next
                .filter(|(turn, _)| turns.get(&seq) == Some(turn))
                .map(|(_, at)| at);
        }
    }
    result
}

/// A live cursor must address exactly the same projection as HTTP history.
/// A divergent live tail is retained by the caller, never replaced from disk.
fn live_session_messages_for_display(
    live: &atomcode_kernel::message::SessionSnapshot,
    session: &crate::legacy_convert::CatalogSessionView,
    timestamps: &TurnTimestamps,
    storage: &NativeSessionManager,
    log: Option<&[atomcode_kernel::session::LoggedEvent]>,
) -> anyhow::Result<Option<Vec<MessageInfo>>> {
    if !display_history::matches_snapshot(live, &session.snapshot) {
        return Ok(None);
    }
    merge_session_messages_for_display(session, timestamps, storage, log, false).map(Some)
}

/// `log`: what the session was read from. One kept some other way has none, and no
/// message of it a source or a tool's pictures.
fn merge_session_messages_for_display(
    session: &crate::legacy_convert::CatalogSessionView,
    turn_timestamps: &TurnTimestamps,
    display_manager: &NativeSessionManager,
    log: Option<&[atomcode_kernel::session::LoggedEvent]>,
    include_reasoning: bool,
) -> anyhow::Result<Vec<MessageInfo>> {
    use atomcode_capabilities::session::{DisplayAnchor, PresentationRole};

    let sources = log
        .map(|events| spec_sources_from_events(&session.snapshot, events))
        .unwrap_or_else(|| MessageSources::unknown(session.snapshot.messages.len()));
    let mut presentation = std::collections::BTreeMap::<usize, Vec<_>>::new();
    for entry in &session.presentation.entries {
        let after_message = match entry.anchor {
            DisplayAnchor::AtStart => 0,
            DisplayAnchor::AfterTurn { turn_id } => session
                .meta
                .turn_stats
                .iter()
                .find(|stat| stat.position_valid && stat.turn_id == turn_id)
                .map(|stat| stat.after_message)
                .ok_or_else(|| {
                    anyhow::anyhow!(t(Msg::WebPresentationReferencesMissingTurnId {
                        turn_id: &turn_id.to_string()
                    }))
                })?,
        };
        presentation.entry(after_message).or_default().push(entry);
    }
    let tool_images = log
        .map(|events| tool_images::from_events(&session.snapshot, events))
        .unwrap_or_default();
    let mut messages =
        Vec::with_capacity(session.snapshot.messages.len() + session.presentation.entries.len());
    let mut append_presentation = |position: usize, messages: &mut Vec<MessageInfo>| {
        for entry in presentation.remove(&position).unwrap_or_default() {
            if entry.role == PresentationRole::User
                && atomcode_capabilities::reminder::is_system_reminder(&entry.text)
            {
                continue;
            }
            messages.push(MessageInfo {
                source_seq: None,
                turn_id: None,
                task_spec_pinned: false,
                reasoning: None,
                role: match entry.role {
                    PresentationRole::User => "user",
                    PresentationRole::Assistant => "assistant",
                }
                .into(),
                content: entry.text.clone(),
                synthetic: false,
                internal_origin: None,
                tool_calls: None,
                tool_result: None,
                artifacts: None,
                images: None,
                created_at: match entry.anchor {
                    DisplayAnchor::AtStart => None,
                    DisplayAnchor::AfterTurn { turn_id } => turn_timestamps
                        .get(&turn_id)
                        .and_then(|timestamp| timestamp.completed_at),
                },
            });
        }
    };
    append_presentation(0, &mut messages);
    for (index, message) in session.snapshot.messages.iter().enumerate() {
        // Advance using the ORIGINAL snapshot position even for hidden entries: persisted
        // PresentationFile anchors and turn_stats are expressed in that coordinate space.
        // Compressing this iterator before applying `index + 1` moves presentation rows to
        // the wrong turn.
        // Preserve the synthetic user-cancel boundary on the wire. UI clients
        // still hide its text while preserving recorded task progress. `/live` snapshots
        // already expose this exact marker through `MessageInfo::from_kernel`;
        // keeping it here makes HTTP history and live replay equivalent.
        let user_interruption = message.is_user_interruption();
        let hidden_internal = message.internal_origin.as_deref()
            == Some(atomcode_kernel::message::LEGACY_COLD_SUMMARY_ORIGIN)
            || (message.synthetic && !user_interruption)
            || (message.role == atomcode_kernel::message::Role::User
                && atomcode_capabilities::reminder::is_system_reminder(&message.text));
        if !hidden_internal {
            let mut info = MessageInfo::from_kernel(message);
            if include_reasoning
                && message.role == atomcode_kernel::message::Role::Assistant
                && message.internal_origin.is_none()
            {
                info.reasoning = message.reasoning.clone();
            }
            if let (Some(result), Some(images)) =
                (info.tool_result.as_mut(), tool_images.get(index))
            {
                result.images = images.clone();
            }
            info.attach_user_source(sources.users[index]);
            info.created_at = sources.times[index].or_else(|| {
                snapshot_message_timestamp(
                    &session.meta,
                    message,
                    index,
                    turn_timestamps,
                    info.turn_id,
                )
            });
            attach_native_display_images(
                &mut info,
                display_manager,
                &session.meta.id,
                &message.text,
            );
            messages.push(info);
        }
        append_presentation(index + 1, &mut messages);
    }
    for (_, entries) in presentation {
        for entry in entries {
            if entry.role == PresentationRole::User
                && atomcode_capabilities::reminder::is_system_reminder(&entry.text)
            {
                continue;
            }
            messages.push(MessageInfo {
                source_seq: None,
                turn_id: None,
                task_spec_pinned: false,
                reasoning: None,
                role: match entry.role {
                    PresentationRole::User => "user",
                    PresentationRole::Assistant => "assistant",
                }
                .into(),
                content: entry.text.clone(),
                synthetic: false,
                internal_origin: None,
                tool_calls: None,
                tool_result: None,
                artifacts: None,
                images: None,
                created_at: match entry.anchor {
                    DisplayAnchor::AtStart => None,
                    DisplayAnchor::AfterTurn { turn_id } => turn_timestamps
                        .get(&turn_id)
                        .and_then(|timestamp| timestamp.completed_at),
                },
            });
        }
    }
    // Re-attach display-only images (VL-preprocessed originals) stashed out of band, so a
    // reloaded session shows the thumbnail instead of the "missing image" placeholder.
    let legacy_sets = std::fs::read(
        display_manager
            .root()
            .join(format!("{}.images.json", session.meta.id)),
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice::<ImageSidecar>(&bytes).ok())
    .unwrap_or_default();
    attach_image_sets(&mut messages, legacy_sets.sets);
    Ok(messages)
}

/// GET /sessions - List all sessions across all projects
async fn get_all_sessions() -> impl IntoResponse {
    match run_session_catalog_io(list_all_sessions).await {
        Ok(sessions) => Json(sessions).into_response(),
        Err(e) => {
            let msg = t(Msg::WebFailedListSessions {
                error: &e.to_string(),
            })
            .into_owned();
            (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response()
        }
    }
}

/// POST /sessions - Create a new session
async fn create_session(
    State(state): State<AppState>,
    Json(req): Json<CreateSessionRequest>,
) -> impl IntoResponse {
    // Determine working directory
    let (id, working_dir) = match req.working_dir {
        Some(dir) => {
            let mut proj = state.project.write().await;
            update_project_state(&mut proj, &dir);
            // An explicit working_dir is used as-is; isolated_workspace has no
            // effect in this branch.
            (uuid::Uuid::new_v4().to_string(), dir)
        }
        None => {
            // Use current project's working directory
            let project = state.project.read().await;
            if req.isolated_workspace {
                // Isolated workspace without an explicit dir: the generated UUID
                // is both the session id and the directory name under the
                // current project dir ({project_dir}/{uuid}, created below if
                // missing).
                let id = uuid::Uuid::new_v4().to_string();
                let dir = project.working_dir.join(&id);
                (id, dir)
            } else {
                (
                    uuid::Uuid::new_v4().to_string(),
                    project.working_dir.clone(),
                )
            }
        }
    };

    // Ensure working directory exists
    if !working_dir.exists() {
        if let Err(error) = std::fs::create_dir_all(&working_dir) {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    t(Msg::WebFailedCreateWorkingDirectory {
                        working_dir: &format!("{:?}", working_dir),
                        error: &error.to_string(),
                    })
                    .into_owned(),
                ),
            )
                .into_response();
        }
    }

    let manager = atomcode_capabilities::session::SessionManager::for_project(
        &working_dir,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let lease = match manager.acquire_lease(&id) {
        Ok(lease) => lease,
        Err(error) => {
            let msg = t(Msg::WebFailedCreateSession {
                error: &error.to_string(),
            })
            .into_owned();
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response();
        }
    };
    let now = atomcode_capabilities::session::now_ms();
    let mut meta =
        atomcode_capabilities::session::SessionMeta::new(&id, working_dir.to_string_lossy(), now);
    meta.owner = atomcode_capabilities::session::StorageOwner::Native;
    if let Some(title) = req.title {
        meta.name = title;
        meta.user_renamed = true;
    }
    let snapshot = atomcode_kernel::message::SessionSnapshot::new(Vec::new());
    let presentation = atomcode_capabilities::session::PresentationFile::default();
    if let Err(e) =
        manager.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta)
    {
        let msg = t(Msg::WebFailedSaveSession {
            error: &e.to_string(),
        })
        .into_owned();
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response();
    }
    drop(lease);

    let project_hash = response_project_hash(&working_dir);

    let response = CreateSessionResponse {
        id: id.clone(),
        name: meta.name.clone(),
        working_dir: working_dir.clone(),
        project_hash,
        created_at: u64::try_from(meta.created_at.max(0)).unwrap_or(0) / 1_000,
    };

    // Broadcast new session creation to other views (sync-mode TUI / other webui tabs)
    // so they follow: create new session with the same ID. Only when the caller has
    // sync enabled — sync-off webui新建对话不应牵连 TUI 新建（issue #850）。
    //
    // A terminal sharing its runtime shares only its own session: a conversation
    // started in the WebUI runs beside it (the page's `/live/switch_session` opens
    // its runtime) instead of moving the terminal to an empty session.
    if req.sync && crate::native_live::embedded_binding().is_none() {
        if let Err(error) = crate::live_api::live_switch_session(id).await {
            let message = t(Msg::WebSessionCreatedLiveSwitchFailed {
                error: &error.to_string(),
            })
            .into_owned();
            return (StatusCode::CONFLICT, Json(message)).into_response();
        }
    }

    (StatusCode::CREATED, Json(response)).into_response()
}

/// POST /sessions/:id/messages - Append externally handled, UI-only messages.
async fn append_session_messages(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(req): Json<AppendSessionMessagesRequest>,
) -> impl IntoResponse {
    let working_dir = match req.working_dir {
        Some(dir) => dir,
        None => {
            let project = state.project.read().await;
            project.working_dir.clone()
        }
    };

    let mut messages = Vec::with_capacity(req.messages.len());
    for msg in req.messages {
        let role = match msg.role.to_ascii_lowercase().as_str() {
            "user" => atomcode_capabilities::session::PresentationRole::User,
            "assistant" => atomcode_capabilities::session::PresentationRole::Assistant,
            _ => {
                let err = t(Msg::WebUnsupportedMessageRole {
                    role: &msg.role.to_string(),
                })
                .into_owned();
                return (StatusCode::BAD_REQUEST, Json(err)).into_response();
            }
        };
        messages.push((role, msg.content));
    }

    let project_hash = response_project_hash(&working_dir);
    let message_count = match crate::legacy_convert::append_catalog_presentation_in_project(
        &project_hash,
        &session_id,
        &messages,
    ) {
        Ok(count) => count,
        Err(error) => {
            let msg = t(Msg::WebFailedSaveSession {
                error: &error.to_string(),
            })
            .into_owned();
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response();
        }
    };

    let response = AppendSessionMessagesResponse {
        success: true,
        session_id,
        message_count,
        project_hash,
    };

    (StatusCode::OK, Json(response)).into_response()
}

/// Search sessions by name across all projects
fn search_sessions_by_name(
    keyword: &str,
    include_unavailable: bool,
) -> std::io::Result<Vec<SessionMetaWithProject>> {
    search_sessions_by_name_in_root(
        &NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env()),
        keyword,
        include_unavailable,
    )
}

fn search_sessions_by_name_in_root(
    sessions_root: &std::path::Path,
    keyword: &str,
    include_unavailable: bool,
) -> std::io::Result<Vec<SessionMetaWithProject>> {
    let keyword_lower = keyword.to_lowercase();
    let mut entries: Vec<_> = catalog_scan_in_root(sessions_root)?
        .entries
        .into_iter()
        .filter(|entry| {
            entry.has_conversation()
                && !entry.delegated()
                && !crate::native_live::background_session_hidden(&entry.id)
        })
        .collect();
    let dirs = WorkingDirs::of(&entries);
    entries.retain(|entry| include_unavailable || dirs.available(entry));
    crate::legacy_convert::repair_catalog_names_for_display_in_root(sessions_root, &mut entries);
    Ok(entries
        .iter()
        .filter(|entry| {
            entry.name.to_lowercase().contains(&keyword_lower)
                || entry
                    .working_dir
                    .to_string_lossy()
                    .to_lowercase()
                    .contains(&keyword_lower)
                || entry.id.to_lowercase().starts_with(&keyword_lower)
        })
        .map(|entry| catalog_entry_with_project(entry, &dirs))
        .collect())
}

#[derive(Deserialize)]
struct SessionReferenceQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    cwd: String,
}

/// Metadata only: neither migrate a legacy session nor read its transcript.
async fn session_reference_candidates(
    Query(query): Query<SessionReferenceQuery>,
) -> impl IntoResponse {
    let root =
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
    let result = tokio::task::spawn_blocking(move || {
        let keyword = query.q.to_lowercase();
        let mut entries: Vec<_> = catalog_scan_in_root(&root)?
            .entries
            .into_iter()
            .filter(atomcode_capabilities::session::reference::available)
            .filter(|e| {
                format!("{} {} {}", e.name, e.working_dir.display(), e.id)
                    .to_lowercase()
                    .contains(&keyword)
            })
            .collect();
        entries.sort_by_key(|e| {
            (
                e.working_dir != std::path::Path::new(&query.cwd),
                std::cmp::Reverse(e.updated_at_ms),
            )
        });
        entries.truncate(100);
        let dirs = WorkingDirs::of(&entries);
        Ok::<_, std::io::Error>(
            entries
                .iter()
                .map(|entry| catalog_entry_with_project(entry, &dirs))
                .collect::<Vec<_>>(),
        )
    })
    .await;
    match result {
        Ok(Ok(entries)) => (StatusCode::OK, Json(entries)).into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(t(Msg::WebNotReadSessionReferences)),
        )
            .into_response(),
    }
}

/// GET /sessions/search?q=keyword - Search sessions by name
async fn search_sessions(Query(query): Query<SearchQuery>) -> impl IntoResponse {
    if query.q.trim().is_empty() && !query.include_unavailable {
        return (
            StatusCode::BAD_REQUEST,
            Json(t(Msg::WebSearchKeywordCannotEmpty)),
        )
            .into_response();
    }

    let keyword = query.q;
    match run_session_catalog_io(move || {
        search_sessions_by_name(&keyword, query.include_unavailable)
    })
    .await
    {
        Ok(sessions) => Json(sessions).into_response(),
        Err(e) => {
            let msg = t(Msg::WebFailedSearchSessions {
                error: &e.to_string(),
            })
            .into_owned();
            (StatusCode::INTERNAL_SERVER_ERROR, Json(msg)).into_response()
        }
    }
}

/// Delete one inactive session aggregate.
///
/// Keep the typed storage error in the anyhow chain: the HTTP boundary must
/// distinguish an active lease (`409`) from missing data (`404`) and an
/// unexpected storage failure (`500`). Flattening everything into
/// `io::Error::other` made that distinction impossible.
fn delete_session_file(project_hash: &str, session_id: &str) -> anyhow::Result<()> {
    crate::legacy_convert::delete_catalog_session_in_project(project_hash, session_id)
}

fn valid_project_bucket(project_bucket: &str) -> bool {
    project_bucket.len() == 16 && project_bucket.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn delete_session_api_error(
    status: StatusCode,
    code: &'static str,
    message: std::borrow::Cow<'static, str>,
) -> (StatusCode, Json<ApiError>) {
    (
        status,
        Json(ApiError {
            success: false,
            error: message.into_owned(),
            code: Some(code.to_string()),
            retryable: Some(false),
        }),
    )
}

fn classify_delete_session_error(error: &anyhow::Error) -> (StatusCode, Json<ApiError>) {
    match error.downcast_ref::<SessionStoreError>() {
        Some(SessionStoreError::SessionInUse { .. }) => delete_session_api_error(
            StatusCode::CONFLICT,
            "SESSION_IN_USE",
            t(Msg::WebSessionOpenElsewhereAnotherAtomcodeProcess),
        ),
        Some(SessionStoreError::NotFound { .. }) => delete_session_api_error(
            StatusCode::NOT_FOUND,
            "SESSION_NOT_FOUND",
            t(Msg::WebSessionNotFound5),
        ),
        Some(SessionStoreError::InvalidId { .. } | SessionStoreError::AmbiguousId { .. }) => {
            delete_session_api_error(
                StatusCode::BAD_REQUEST,
                "INVALID_SESSION",
                t(Msg::WebSessionIdentifierInvalid),
            )
        }
        _ => delete_session_api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DELETE_FAILED",
            t(Msg::WebFailedDeleteSessionCheckAtomcodeLogs),
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct RepairSessionRequest {
    #[serde(default)]
    pub apply: bool,
}

#[derive(Debug, Serialize)]
pub struct RepairSessionResponse {
    pub success: bool,
    pub status: &'static str,
    pub applied: bool,
    pub metadata: &'static str,
    pub snapshot: &'static str,
    pub presentation: &'static str,
    pub transcript: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_count: Option<usize>,
}

fn transcript_state(manager: &NativeSessionManager, id: &str) -> &'static str {
    let Ok(path) = manager.jsonl_path(id) else {
        return "invalid";
    };
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_file() => "unsafe",
        Ok(metadata) if metadata.len() == 0 => "empty",
        Ok(_) => "present",
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing",
        Err(_) => "unreadable",
    }
}

fn repair_session_file(
    project_hash: &str,
    session_id: &str,
    apply: bool,
) -> Result<RepairSessionResponse, RepairSessionFailure> {
    let manager = NativeSessionManager::with_root(
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env())
            .join(project_hash),
    );
    repair_session_with_manager(&manager, session_id, apply).map_err(|error| RepairSessionFailure {
        transcript: transcript_state(&manager, session_id),
        error,
    })
}

#[derive(Debug)]
struct RepairSessionFailure {
    error: SessionStoreError,
    transcript: &'static str,
}

fn repair_session_with_manager(
    manager: &NativeSessionManager,
    session_id: &str,
    apply: bool,
) -> Result<RepairSessionResponse, SessionStoreError> {
    let lease = manager.acquire_lease(session_id)?;
    let outcome = manager.repair_missing_presentation(&lease, apply)?;
    let transcript = transcript_state(manager, session_id);
    use atomcode_capabilities::session::NativeSessionRepairOutcome as Outcome;
    let (status, applied, presentation, message_count) = match outcome {
        Outcome::Healthy(session) => ("healthy", false, "valid", session.snapshot.messages.len()),
        Outcome::RepairableMissingPresentation { snapshot, .. } => (
            "repairable_missing_presentation",
            false,
            "missing",
            snapshot.messages.len(),
        ),
        Outcome::Repaired(session) => ("repaired", true, "valid", session.snapshot.messages.len()),
    };
    Ok(RepairSessionResponse {
        success: true,
        status,
        applied,
        metadata: "valid",
        snapshot: "valid",
        presentation,
        transcript,
        message_count: Some(message_count),
    })
}

fn repair_artifact_kind(error: &SessionStoreError) -> Option<(&'static str, &'static str)> {
    fn normalize(kind: &str) -> Option<&'static str> {
        if matches!(kind, "session meta" | "meta turn stats" | "metadata") {
            Some("metadata")
        } else if kind.starts_with("snapshot") {
            Some("snapshot")
        } else if kind.starts_with("presentation") {
            Some("presentation")
        } else {
            None
        }
    }

    match error {
        SessionStoreError::NotFound { path } => match path.extension().and_then(|ext| ext.to_str())
        {
            Some("snapshot") => Some(("snapshot", "missing")),
            Some("presentation") => Some(("presentation", "missing")),
            _ => None,
        },
        SessionStoreError::Corrupt { kind, .. } => normalize(kind).map(|kind| (kind, "corrupt")),
        SessionStoreError::FutureSchema { kind, .. } => {
            normalize(kind).map(|kind| (kind, "future_schema"))
        }
        SessionStoreError::TooLarge { kind, .. } => normalize(kind).map(|kind| (kind, "too_large")),
        SessionStoreError::UnsafeFile { path, .. } => {
            match path.extension().and_then(|ext| ext.to_str()) {
                Some("meta") => Some(("metadata", "unsafe")),
                Some("snapshot") => Some(("snapshot", "unsafe")),
                Some("presentation") => Some(("presentation", "unsafe")),
                _ => None,
            }
        }
        SessionStoreError::OwnershipConflict { .. } => Some(("metadata", "non_native_owner")),
        _ => None,
    }
}

fn not_repairable_response(
    artifact: &'static str,
    state: &'static str,
    transcript: &'static str,
) -> RepairSessionResponse {
    let mut response = RepairSessionResponse {
        success: false,
        status: "not_repairable",
        applied: false,
        metadata: "valid",
        snapshot: "valid",
        presentation: "valid",
        transcript,
        message_count: None,
    };
    match artifact {
        "metadata" | "meta" => {
            response.metadata = state;
            response.snapshot = "unchecked";
            response.presentation = "unchecked";
        }
        "snapshot" => {
            response.snapshot = state;
            response.presentation = "unchecked";
        }
        "presentation" => response.presentation = state,
        _ => {
            response.metadata = "unchecked";
            response.snapshot = "unchecked";
            response.presentation = "unchecked";
        }
    }
    response
}

fn classify_repair_session_error(
    error: &SessionStoreError,
    transcript: &'static str,
) -> axum::response::Response {
    match error {
        SessionStoreError::SessionInUse { .. } => delete_session_api_error(
            StatusCode::CONFLICT,
            "SESSION_IN_USE",
            t(Msg::WebSessionOpenElsewhereAnotherAtomcodeProcess),
        )
        .into_response(),
        SessionStoreError::NotFound { path }
            if path.extension().and_then(|ext| ext.to_str()) == Some("meta") =>
        {
            delete_session_api_error(
                StatusCode::NOT_FOUND,
                "SESSION_NOT_FOUND",
                t(Msg::WebSessionMetadataNotFound),
            )
            .into_response()
        }
        SessionStoreError::InvalidId { .. } | SessionStoreError::AmbiguousId { .. } => {
            delete_session_api_error(
                StatusCode::BAD_REQUEST,
                "INVALID_SESSION",
                t(Msg::WebProjectSessionIdentifierInvalid),
            )
            .into_response()
        }
        _ if repair_artifact_kind(error).is_some() => {
            let (artifact, state) = repair_artifact_kind(error).expect("guarded above");
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(not_repairable_response(artifact, state, transcript)),
            )
                .into_response()
        }
        _ => delete_session_api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "REPAIR_FAILED",
            t(Msg::WebFailedInspectRepairSessionCheckAtomcode),
        )
        .into_response(),
    }
}

/// POST /projects/:hash/sessions/:id/repair - Inspect or explicitly repair a session.
async fn repair_session(
    Path((hash, id)): Path<(String, String)>,
    Json(request): Json<RepairSessionRequest>,
) -> impl IntoResponse {
    if !valid_project_bucket(&hash) {
        return delete_session_api_error(
            StatusCode::BAD_REQUEST,
            "INVALID_SESSION",
            t(Msg::WebProjectSessionIdentifierInvalid),
        )
        .into_response();
    }
    let task = tokio::task::spawn_blocking(move || repair_session_file(&hash, &id, request.apply));
    match task.await {
        Ok(Ok(response)) => (StatusCode::OK, Json(response)).into_response(),
        Ok(Err(failure)) => {
            tracing::warn!(error = %failure.error, "session repair was rejected");
            classify_repair_session_error(&failure.error, failure.transcript)
        }
        Err(error) => {
            tracing::error!(error = %error, "session repair task failed");
            delete_session_api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "REPAIR_FAILED",
                t(Msg::WebFailedInspectRepairSessionCheckAtomcode),
            )
            .into_response()
        }
    }
}

/// DELETE /projects/:hash/sessions/:id - Delete a session
async fn delete_session(
    State(state): State<AppState>,
    axum::Extension(client_mode): axum::Extension<SessionMode>,
    Path((hash, id)): Path<(String, String)>,
) -> impl IntoResponse {
    let session_uuid = uuid::Uuid::parse_str(&id).ok();
    let state_clone = state.clone();
    daemon_scope(&state, session_uuid, client_mode, || async move {
        if !valid_project_bucket(&hash) {
            tracing::warn!(project_bucket = %hash, "rejected invalid session delete request");
            return delete_session_api_error(
                StatusCode::BAD_REQUEST,
                "INVALID_SESSION",
                t(Msg::WebProjectSessionIdentifierInvalid),
            )
            .into_response();
        }
        // A displayed session can still be the runtime's idle binding, which
        // keeps its lease for the whole binding lifetime. Do not bypass that
        // lease: ask the runtime that holds **this** session — the terminal's,
        // or one opened beside it — to transition to a fresh staged session
        // first. Its active turn fails closed as SESSION_BUSY; a lease held
        // by anyone else (another atomcode, a /chat run here) as SESSION_IN_USE.
        let current_binding = match crate::native_live::binding_in(&id) {
            Some(binding) => {
                let sessions_root = NativeSessionManager::sessions_root(
                    &atomcode_coding::config::product_dirs_from_env(),
                );
                match run_session_catalog_io(move || catalog_scan_in_root(&sessions_root)).await {
                    Ok(scan)
                        if binding_targets_catalog_location(
                            &scan.entries,
                            &binding,
                            &hash,
                            &id,
                        ) =>
                    {
                        Some(binding)
                    }
                    Ok(_) => None,
                    Err(error) => {
                        tracing::warn!(
                            project_bucket = %hash,
                            session_id = %id,
                            error = %error,
                            "failed to resolve current session catalog location before delete"
                        );
                        None
                    }
                }
            }
            None => None,
        };
        if let Some(binding) = current_binding {
            match crate::native_live::fresh_session(&binding).await {
                Ok(outcome) => {
                    if let Some(error) = outcome.projection_error {
                        // The runtime already moved to `outcome.changed` and
                        // released the old lease. Its SessionChanged event also
                        // repairs the live projection asynchronously, so the
                        // lease-protected delete can safely continue.
                        tracing::warn!(
                            project_bucket = %hash,
                            session_id = %id,
                            replacement_session_id = ?outcome.changed.session_id,
                            error = ?error,
                            "current session was released but its live projection is still pending"
                        );
                    }
                }
                Err(error) => match error {
                    crate::live_hub::HubError::ActiveTurn => {
                        return delete_session_api_error(
                            StatusCode::CONFLICT,
                            "SESSION_BUSY",
                            t(Msg::WebSessionActiveTurnStopTryAgain),
                        )
                        .into_response();
                    }
                    // Another transition won the race after the exact binding
                    // was observed. Do not fresh its replacement; continue to
                    // lease-protected deletion. If the requested session is
                    // still owned, acquire_lease returns SESSION_IN_USE.
                    crate::live_hub::HubError::StaleBinding
                    | crate::live_hub::HubError::RuntimeGenerationChanged { .. } => {}
                    error => {
                        tracing::warn!(
                            project_bucket = %hash,
                            session_id = %id,
                            error = ?error,
                            "failed to release current session before delete"
                        );
                        return delete_session_api_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "DELETE_FAILED",
                            t(Msg::WebFailedReleaseCurrentSessionBeforeDeleting),
                        )
                        .into_response();
                    }
                },
            }
        }

        let delete_hash = hash.clone();
        let delete_id = id.clone();
        let deleted =
            tokio::task::spawn_blocking(move || delete_session_file(&delete_hash, &delete_id))
                .await;
        match deleted {
            Ok(Ok(())) => {
                state_clone.telemetry.track(Event::UseCommand {
                    type_: "delete_session".into(),
                    success: Some(true),
                    error_kind: None,
                    error_data: None,
                });
                let msg = t(Msg::WebSessionDeletedSuccessfully {
                    id: &id.to_string(),
                })
                .into_owned();
                (StatusCode::OK, Json(msg)).into_response()
            }
            Ok(Err(e)) => {
                let response = classify_delete_session_error(&e);
                if response.0 == StatusCode::INTERNAL_SERVER_ERROR {
                    tracing::error!(
                        project_bucket = %hash,
                        session_id = %id,
                        error = ?e,
                        "failed to delete session"
                    );
                }
                response.into_response()
            }
            Err(error) => {
                tracing::error!(
                    project_bucket = %hash,
                    session_id = %id,
                    error = %error,
                    "session delete task failed"
                );
                delete_session_api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DELETE_FAILED",
                    t(Msg::WebFailedDeleteSessionCheckAtomcodeLogs),
                )
                .into_response()
            }
        }
    })
    .await
}

/// Rename request body
#[derive(Debug, Deserialize)]
pub struct RenameRequest {
    pub name: String,
}

/// Rename a session
fn rename_session_file(
    project_hash: &str,
    session_id: &str,
    new_name: &str,
) -> std::io::Result<()> {
    crate::legacy_convert::rename_catalog_session_in_project(project_hash, session_id, new_name)
        .map(|_| ())
        .map_err(std::io::Error::other)
}

/// PATCH /projects/:hash/sessions/:id/rename - Rename a session
async fn rename_session(
    State(state): State<AppState>,
    axum::Extension(client_mode): axum::Extension<SessionMode>,
    Path((hash, id)): Path<(String, String)>,
    Json(req): Json<RenameRequest>,
) -> impl IntoResponse {
    let session_uuid = uuid::Uuid::parse_str(&id).ok();
    let state_clone = state.clone();
    daemon_scope(&state, session_uuid, client_mode, || async move {
        match rename_session_file(&hash, &id, &req.name) {
            Ok(()) => {
                native_live::name_session(&id, &req.name).await;
                state_clone.telemetry.track(Event::UseCommand {
                    type_: "rename".into(),
                    success: Some(true),
                    error_kind: None,
                    error_data: None,
                });
                let msg = t(Msg::WebSessionRenamed {
                    id: &id.to_string(),
                    name: &req.name.to_string(),
                })
                .into_owned();
                (StatusCode::OK, Json(msg)).into_response()
            }
            Err(e) => {
                let msg = t(Msg::WebFailedRenameSession {
                    error: &e.to_string(),
                })
                .into_owned();
                (StatusCode::NOT_FOUND, Json(msg)).into_response()
            }
        }
    })
    .await
}

/// Model info for API response
#[derive(Debug, Serialize)]
pub struct ModelInfo {
    pub model_card_status: &'static str,
    pub model_card_id: Option<String>,
    pub context_window: usize,
    pub supports_vision: Option<bool>,
    /// Provider name
    pub provider: String,
    /// The account it hangs off, and what to call that account on screen — the
    /// name the settings page and the terminal use too.
    pub account: String,
    pub account_label: String,
    /// The name the person gave this model, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Model identifier
    pub model: String,
    /// Provider type (claude, openai, ollama)
    pub provider_type: String,
    /// Whether this is the default provider
    pub is_default: bool,
    /// Whether this concrete model endpoint accepts `reasoning_effort`.
    pub effort_applicable: bool,
    /// Current `reasoning_effort`: `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`,
    /// or `null` (the model's own default). Lets the webui reflect the active
    /// effort in the selector.
    pub reasoning_effort: Option<String>,
    /// The reasoning-effort LEVELS this endpoint exposes (subset of
    /// low/medium/high/max, canonical order). Lets the webui restrict its
    /// selector; an unrestricted endpoint lists all four (never empty).
    pub effort_levels: Vec<String>,
}

/// Build the `/models` list from the UNIFIED model catalog (`logical_models`)
/// so folded CodingPlan / new-schema `[models.*]` models — which no longer live
/// in `config.providers` — appear in the webui + VSCode model pickers, matching
/// `/config` (`config_response`) and `/providers` (`get_providers`). The old
/// body iterated only `config.providers` and so silently dropped them.
fn models_from_config(config: &Config) -> Vec<ModelInfo> {
    let default_selection = config.effective_model_selection().unwrap_or_default();
    let logical = config.logical_models();
    let mut ids: Vec<&String> = logical.keys().collect();
    ids.sort();
    ids.into_iter()
        .filter_map(|id| {
            let account = &logical.get(id)?.account;
            config.provider_config_for_selection(id).map(|p| ModelInfo {
                provider: id.clone(),
                account: account.clone(),
                account_label: atomcode_config::provider_book::account_label(config, account),
                display_name: config
                    .models
                    .get(id)
                    .and_then(|model| model.display_name.clone())
                    .filter(|name| !name.trim().is_empty()),
                model_card_status: atomcode_capabilities::model_cards::status(&p.model),
                model_card_id: atomcode_capabilities::model_cards::resolve_id(&p.model)
                    .map(str::to_owned),
                context_window: p.context_window,
                supports_vision: p.supports_vision,
                model: p.model.clone(),
                provider_type: p.provider_type.clone(),
                is_default: id == &default_selection,
                // A selector needs known choices, not just a default or fixed value.
                // The wire can still send a configured fixed value without a selector.
                effort_applicable: !atomcode_config::config::declared_effort_levels(
                    p.reasoning_effort_levels.as_deref(),
                )
                .is_empty(),
                // Clamp to the allowed levels so the webui trigger never shows a
                // level the dropdown hides (then drop the `auto` sentinel).
                reasoning_effort: atomcode_config::config::clamp_effort_to_levels(
                    p.reasoning_effort.as_deref(),
                    p.reasoning_effort_levels.as_deref(),
                )
                .filter(|effort| !effort.eq_ignore_ascii_case("auto")),
                effort_levels: atomcode_config::config::declared_effort_levels(
                    p.reasoning_effort_levels.as_deref(),
                )
                .into_iter()
                .map(str::to_string)
                .collect(),
            })
        })
        .collect()
}

/// GET /models - List all selectable models from the unified catalog.
async fn get_models() -> impl IntoResponse {
    // No file yet is a person who has set nothing up: an empty list, which the
    // page answers with a way to add a model — not a failure.
    let config = match api_config::load_config() {
        Ok(c) => c,
        Err(_e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(Vec::<ModelInfo>::new()),
            )
                .into_response();
        }
    };

    (StatusCode::OK, Json(models_from_config(&config))).into_response()
}

/// Resolve the model selection used by `/chat` through the unified config boundary.
///
/// New-schema CodingPlan models live in `[models.*]` and therefore are not present in
/// the legacy `config.providers` map. Keep the selection id intact for the runtime while
/// projecting the flattened provider config needed by image preprocessing and runtime
/// metadata.
fn resolve_chat_provider(
    config: &Config,
    requested: Option<String>,
) -> anyhow::Result<(String, atomcode_config::config::provider::ProviderConfig)> {
    let selection = requested
        .or_else(|| config.effective_model_selection())
        .ok_or_else(|| anyhow::anyhow!(t(Msg::WebNoModelSelected)))?;
    let provider = config
        .provider_config_for_selection(&selection)
        .ok_or_else(|| {
            anyhow::anyhow!(t(Msg::WebProviderNotFound7 {
                selection: &selection.to_string()
            }))
        })?;
    Ok((selection, provider))
}

// ============== Streaming Chat API ==============

/// Chat request body
#[derive(Debug, Deserialize)]
pub struct ChatRequest {
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// User message content
    pub message: String,
    /// Working directory (defaults to current dir)
    #[serde(default)]
    pub working_dir: Option<PathBuf>,
    /// Provider name (defaults to configured default)
    #[serde(default)]
    pub provider: Option<String>,
    /// Session ID to continue (optional, creates new if not provided)
    #[serde(default)]
    pub session_id: Option<String>,
    /// Per-request cancellation key supplied by the webui. Unlike `session_id`,
    /// this is available during the first turn of a brand-new conversation.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Attached images (base64). Empty = text-only. The native `/chat` path forwards
    /// them to vision-capable models and uses the configured VL preprocessor when the
    /// active model is text-only, matching `/live` and the TUI.
    #[serde(default)]
    pub images: Vec<ImageInput>,
    /// Optional per-request approval mode. When absent, the daemon falls back
    /// to the current runtime mode set via `/approval_mode` or `/live/mode`.
    #[serde(default)]
    pub approval_mode: Option<crate::approval_mode::ApprovalMode>,
    /// Create the session with an isolated workspace dir (mirrors POST /sessions):
    /// a fresh UUID is both the session id and the subdir name under the current
    /// project dir. Only honored when `session_id` is absent.
    #[serde(default)]
    pub isolated_workspace: Option<bool>,
    /// Capability declaration: the client implements the typed
    /// `/chat/user-input` answer endpoint. VS Code clients must set this to
    /// receive structured questions — older extensions that omit it degrade
    /// to the immediate `Value::Null` answer instead of idling out the full
    /// fallback timeout per question. WebUI clients always implement the
    /// endpoint, so they do not need to declare it.
    #[serde(default)]
    pub interactive_user_input: Option<bool>,
}

/// One attached image from the webui (base64-encoded), mapped to core `ImagePart`.
#[derive(Debug, Deserialize)]
pub struct ImageInput {
    /// MIME type, e.g. "image/png".
    pub media_type: String,
    /// Base64-encoded image bytes (no data-URL prefix).
    pub data: String,
}

/// SSE event types for streaming chat
#[derive(Debug, Serialize)]
#[serde(tag = "type")]
pub enum ChatEvent {
    #[serde(rename = "context_compacting")]
    ContextCompacting { active: bool },
    #[serde(rename = "context_summary")]
    ContextSummary { count: u64, record: bool },
    /// The kernel has started this turn and its session services are mounted.
    #[serde(rename = "turn_started")]
    TurnStarted,
    /// The message of this request was stopped before the model could have it (a
    /// hook was still judging it). It is not in the conversation; the `done` of
    /// its turn follows.
    #[serde(rename = "input_withdrawn")]
    InputWithdrawn,
    /// The model has a message sent with `/chat/steer`: it stands at this point
    /// of the conversation.
    #[serde(rename = "steered")]
    Steered { client_input_id: String },
    /// A message sent with `/chat/steer` was stopped before the model had it. It
    /// is not in the conversation.
    #[serde(rename = "steer_withdrawn")]
    SteerWithdrawn { client_input_id: String },
    /// Exact provider/model resolved for this request.
    #[serde(rename = "runtime_info")]
    RuntimeInfo { provider: String, model: String },
    /// Canonical native session identity for this operation. Emitted as soon as
    /// the daemon has allocated or resolved the session, before provider work can
    /// delay the first turn. Clients must use this id for every later request.
    #[serde(rename = "session_assigned")]
    SessionAssigned { session_id: String },
    /// Tool batch started (all tools in this assistant turn)
    #[serde(rename = "tool_batch")]
    ToolBatchStarted {
        calls: Vec<atomcode_kernel::event::ToolBatchCall>,
    },
    /// LLM text delta
    #[serde(rename = "text")]
    TextDelta { content: String },
    /// LLM reasoning/thinking content
    #[serde(rename = "reasoning")]
    ReasoningDelta { content: String },
    /// The next assistant round is an internal continuation (e.g. automatic
    /// verification), not part of the user-facing answer. Additive: clients
    /// that do not know this event ignore it.
    #[serde(rename = "internal_round")]
    InternalRound { origin: String },
    /// Tool call started
    #[serde(rename = "tool_start")]
    ToolCallStarted {
        id: String,
        name: String,
        arguments: String,
    },
    /// Real-time tool output chunk
    #[serde(rename = "tool_output")]
    ToolOutputChunk { chunk: String },
    /// Ephemeral latest-wins tool activity; never persisted as output.
    #[serde(rename = "tool_progress")]
    ToolProgress { id: String, progress: String },
    /// Tool call completed
    #[serde(rename = "tool_result")]
    ToolCallResult {
        id: String,
        name: String,
        output: String,
        success: bool,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageData>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff_stats: Option<atomcode_capabilities::tools::edit::EditLineCounts>,
    },
    /// Token usage update
    #[serde(rename = "tokens")]
    TokenUsage {
        prompt: usize,
        completion: usize,
        total: usize,
    },
    /// Artifact started - detected code block or HTML
    #[serde(rename = "artifact_start")]
    ArtifactStart {
        id: String,
        artifact_type: String,    // "code", "html", "markdown"
        language: Option<String>, // for code blocks
        title: Option<String>,
    },
    /// Artifact content chunk
    #[serde(rename = "artifact_content")]
    ArtifactContent { id: String, content: String },
    /// Artifact ended
    #[serde(rename = "artifact_end")]
    ArtifactEnd { id: String },
    /// Chat completed
    #[serde(rename = "done")]
    Done {
        tokens: usize,
        tool_calls: usize,
        session_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        stats: Option<TurnStatsWire>,
        /// Native runtime terminal reason. Additive so older clients can keep
        /// treating `done` as before while newer clients distinguish success,
        /// cancellation, safety fuses, provider failure, and timeouts.
        #[serde(skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
        /// Last runtime error associated with this terminal, when available.
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// A tool requires user approval. The browser must POST the decision
    /// back to `/chat/permission` with session_id, call_id and approval_id. The
    /// runtime waits until a matching decision arrives or the turn is cancelled.
    #[serde(rename = "permission_request")]
    PermissionRequest {
        session_id: String,
        /// Fresh one-shot HTTP approval identity, distinct from provider tool IDs.
        #[serde(skip_serializing_if = "Option::is_none")]
        approval_id: Option<String>,
        tool_name: String,
        reason: String,
        call_id: String,
        arguments: String,
        /// Whether the client may show the session-wide "allow all Bash" button
        /// for this call. Omitted (false) for everything but a non-sensitive bash.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_all_bash: bool,
        /// This call needs an answer of its own: an "always allow" would not hold,
        /// so the client must not offer one. Omitted when false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        once: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        can_edit_command: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_rule: Option<atomcode_capabilities::tools::approval::ProjectRuleProposal>,
    },
    /// Retire only the browser card that represented this native approval.
    #[serde(rename = "permission_resolved")]
    PermissionResolved {
        call_id: String,
        approval_id: String,
    },
    /// The model asks the user a structured question. The browser answers through
    /// `/chat/user-input`, correlated by session and native request id.
    #[serde(rename = "user_input_request")]
    UserInputRequest {
        session_id: String,
        request_id: u64,
        #[serde(flatten)]
        payload: serde_json::Value,
    },
    /// The request was answered or declined through the runtime boundary.
    #[serde(rename = "user_input_resolved")]
    UserInputResolved { request_id: u64 },
    /// A security policy stopped the turn and offers only driver-owned, safe
    /// recovery actions. Rejected commands and credentials are never included.
    #[serde(rename = "policy_intervention")]
    PolicyIntervention {
        intervention_id: u64,
        code: atomcode_kernel::event::PolicyInterventionCode,
        actions: Vec<atomcode_kernel::event::PolicyRecoveryAction>,
    },
    /// Chat was stopped by user
    #[serde(rename = "stopped")]
    Stopped,
    /// Error occurred
    #[serde(rename = "error")]
    Error { message: String },
    /// Non-fatal advisory (e.g. "conversation compacted"). A distinct severity from
    /// `Error` so clients render a muted notice instead of a red error.
    #[serde(rename = "warning")]
    Warning { message: String },
    /// Internal until the response polls it. Emits the existing warning wire shape.
    #[serde(skip)]
    StartupAdvisory {
        project_bucket: String,
        session_id: String,
        message: String,
    },
    /// Routine automatic retry diagnostics; clients keep these out of live status.
    #[serde(rename = "provider_retry")]
    ProviderRetry { message: String },
    /// Auxiliary session persistence failed. Clients must display this outside
    /// the assistant message timeline.
    #[serde(rename = "persistence_warning")]
    PersistenceWarning { message: String },
    /// Rate-limit hit: provider has throttled requests. Carries display-ready reset
    /// time and label so the client can render a countdown notice.
    #[serde(rename = "rate_limited")]
    RateLimited {
        reset_at_display: String,
        reset_label: String,
        secs_until_reset: Option<u64>,
        /// `true` = WaitAndRetry (kernel will sleep then retry automatically);
        /// `false` = Pause (kernel stopped the turn, user must act).
        #[serde(default)]
        auto_resuming: bool,
        /// Provider's own 429 message (no `HTTP …:` prefix), for the generic pause.
        #[serde(default)]
        server_message: Option<String>,
    },
}

#[derive(Debug, Serialize)]
pub struct TurnStatsWire {
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<u64>,
    duration_ms: u64,
    rounds: usize,
    tool_calls: usize,
    prompt_tokens: usize,
    completion_tokens: usize,
    cached_tokens: usize,
}

impl From<atomcode_coding::RuntimeTurnStats> for TurnStatsWire {
    fn from(stats: atomcode_coding::RuntimeTurnStats) -> Self {
        Self {
            turn_id: None,
            duration_ms: stats.duration.as_millis().min(u128::from(u64::MAX)) as u64,
            rounds: stats.turn_count,
            tool_calls: stats.tool_call_count,
            prompt_tokens: stats.prompt_tokens,
            completion_tokens: stats.completion_tokens,
            cached_tokens: stats.cached_tokens,
        }
    }
}

/// The turn's number in its session, which is what the transcript, the turn
/// navigation and `/chat/recap` go by. The runtime's own `turn_id` restarts at 1
/// with every runtime, and `/chat` opens a runtime per request.
pub(crate) fn session_turn_id(
    snapshot: &atomcode_kernel::message::SessionSnapshot,
    runtime_turn_id: u64,
) -> u64 {
    match snapshot.turn_counter {
        0 => runtime_turn_id,
        turn => turn,
    }
}

/// What a person is told of an engine error: a failed request (the one kind that
/// says whether it can be retried) is explained, with the original error under it.
pub(crate) fn shown_error(message: String, retryable: Option<bool>) -> String {
    match retryable {
        Some(_) => atomcode_i18n::provider_error::advice_with_original(&message),
        None => message,
    }
}

pub(crate) fn stop_reason_wire(reason: atomcode_kernel::event::StopReason) -> &'static str {
    use atomcode_kernel::event::StopReason;

    match reason {
        StopReason::Stopped => "stopped",
        StopReason::MaxRounds => "max_rounds",
        StopReason::RepeatLoop => "repeat_loop",
        StopReason::ToolLoopDetected => "tool_loop_detected",
        StopReason::MaxContinuations => "max_continuations",
        StopReason::ProviderError => "provider_error",
        StopReason::InternalError => "internal_error",
        StopReason::Timeout => "timeout",
        StopReason::Cancelled => "cancelled",
        StopReason::PromptRejected => "prompt_rejected",
        StopReason::PolicyDenied => "policy_denied",
        StopReason::RateLimited => "rate_limited",
        _ => "unknown",
    }
}

#[cfg(test)]
mod chat_event_type_tests {
    /// The Android notification reads this by name. A rename here would quietly
    /// turn "waiting for your approval" back into "idle" on every phone, with no
    /// compile error anywhere — the field is only ever consumed as JSON.
    #[test]
    fn health_wire_shape_carries_pending_approvals() {
        let json = serde_json::to_value(super::HealthResponse {
            status: "ok",
            version: "1",
            service: "atomcode-daemon",
            binary_hash: "x",
            instance_id: "id".into(),
            capabilities: &[],
            active_chats: 1,
            active_live: 0,
            last_turns: Vec::new(),
            pending_approvals: 2,
        })
        .unwrap();
        assert_eq!(
            json.get("pending_approvals")
                .and_then(|value| value.as_u64()),
            Some(2)
        );
    }

    #[test]
    fn internal_agent_failure_has_a_distinct_wire_reason() {
        assert_eq!(
            super::stop_reason_wire(atomcode_kernel::event::StopReason::InternalError),
            "internal_error"
        );
    }
    use super::{ChatEvent, ChatRuntimeProjector};

    #[test]
    fn runtime_info_serializes_the_exact_resolved_selection() {
        let json = serde_json::to_value(ChatEvent::RuntimeInfo {
            provider: "main".into(),
            model: "model-x".into(),
        })
        .unwrap();

        assert_eq!(json["type"], "runtime_info");
        assert_eq!(json["provider"], "main");
        assert_eq!(json["model"], "model-x");
        assert!(json.get("config_revision").is_none());
    }

    #[test]
    fn session_assignment_is_an_additive_non_terminal_event() {
        let json = serde_json::to_value(ChatEvent::SessionAssigned {
            session_id: "session-1".into(),
        })
        .unwrap();

        assert_eq!(json["type"], "session_assigned");
        assert_eq!(json["session_id"], "session-1");
    }

    #[test]
    fn tool_batch_payload_is_kernel_native() {
        let calls: Vec<atomcode_kernel::event::ToolBatchCall> =
            vec![atomcode_kernel::event::ToolBatchCall {
                id: "call-1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
                parallel_safe: true,
            }];

        let event = ChatEvent::ToolBatchStarted { calls };
        let json = serde_json::to_value(event).unwrap();
        assert_eq!(json["calls"][0]["id"], "call-1");
    }

    #[test]
    fn native_tool_batch_reaches_chat_without_core_projection() {
        let mut projector = ChatRuntimeProjector::default();
        let events =
            projector.project_agent(atomcode_kernel::event::AgentEvent::ToolBatchStarted {
                batch_id: "batch-1".into(),
                calls: vec![atomcode_kernel::event::ToolBatchCall {
                    id: "call-1".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                    parallel_safe: true,
                }],
            });

        assert!(matches!(
            events.as_slice(),
            [ChatEvent::ToolBatchStarted { calls }] if calls[0].id == "call-1"
        ));
    }

    #[test]
    fn internal_continuation_reaches_chat_as_internal_round() {
        let mut projector = ChatRuntimeProjector::default();
        let events =
            projector.project_agent(atomcode_kernel::event::AgentEvent::InternalContinuation {
                origin: "verify_cadence".into(),
            });

        assert!(matches!(
            events.as_slice(),
            [ChatEvent::InternalRound { origin }] if origin == "verify_cadence"
        ));
        let json = serde_json::to_value(ChatEvent::InternalRound {
            origin: "verify_cadence".into(),
        })
        .unwrap();
        assert_eq!(json["type"], "internal_round");
        assert_eq!(json["origin"], "verify_cadence");
    }

    #[test]
    fn a_turn_that_never_ended_is_reported_with_the_runtime_s_own_error() {
        let mut projector = ChatRuntimeProjector::default();
        let _ = projector.project_agent(atomcode_kernel::event::AgentEvent::Error {
            message: "session \"s\" is already in use by another runtime".into(),
            http_status: None,
            code: None,
            retryable: None,
            retry_after_secs: None,
            ends_turn: false,
        });
        assert!(projector.unterminated_reason().contains("already in use"));
        // With nothing said, the generic line.
        assert!(ChatRuntimeProjector::default()
            .unterminated_reason()
            .contains("stopped before the turn finished"));
    }

    #[test]
    fn native_usage_updates_chat_summary() {
        let mut projector = ChatRuntimeProjector::default();
        let meta = atomcode_kernel::message::MessageMeta {
            tokens: atomcode_kernel::stream::TokenUsage {
                prompt: 7,
                completion: 5,
                cached: 2,
            },
            ..Default::default()
        };
        let events = projector.project_agent(atomcode_kernel::event::AgentEvent::Usage(meta));

        assert!(matches!(
            events.as_slice(),
            [ChatEvent::TokenUsage {
                prompt: 7,
                completion: 5,
                total: 12
            }]
        ));
        assert_eq!(projector.total_tokens, 12);
    }

    #[test]
    fn turn_stats_wire_keeps_runtime_totals() {
        let stats = atomcode_coding::RuntimeTurnStats {
            duration: std::time::Duration::from_millis(10_700),
            turn_count: 2,
            tool_call_count: 3,
            prompt_tokens: 120,
            completion_tokens: 30,
            cached_tokens: 90,
            ..Default::default()
        };

        let json = serde_json::to_value(super::TurnStatsWire::from(stats)).unwrap();
        assert_eq!(json["duration_ms"], 10_700);
        assert_eq!(json["rounds"], 2);
        assert_eq!(json["tool_calls"], 3);
        assert_eq!(json["prompt_tokens"], 120);
        assert_eq!(json["completion_tokens"], 30);
        assert_eq!(json["cached_tokens"], 90);
    }

    #[test]
    fn native_policy_intervention_reaches_non_live_chat_without_secret_material() {
        let mut projector = ChatRuntimeProjector::default();
        let events =
            projector.project_agent(atomcode_kernel::event::AgentEvent::PolicyIntervention {
                intervention: atomcode_kernel::event::PolicyIntervention::credential_shell_blocked(
                ),
            });

        let json = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(json["type"], "policy_intervention");
        assert_eq!(json["code"], "credential_shell_blocked");
        assert!(json.get("command").is_none());
        assert!(json.get("credential").is_none());
    }

    #[test]
    fn native_approval_request_keeps_runtime_correlation() {
        let routes = crate::permission_bridge::PermissionResponders::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        routes.register("session-1".into(), tx);
        routes.pending_call("session-1", Some("call-42"));
        let approval_id = routes.approval_id("session-1", "call-42").unwrap();
        let mut projector = ChatRuntimeProjector {
            permission_routes: Some(routes),
            ..Default::default()
        };
        let request = atomcode_coding::RuntimeRequest {
            id: 42,
            kind: atomcode_capabilities::tools::APPROVAL_KIND.into(),
            payload: serde_json::json!({
                "call_id": "call-42",
                "tool": "bash",
                "reason": "the exact backend reason",
                "project_rule": {"rule":"Bash(git status)", "file":"/project/settings.local.json"},
                "args": "{\"command\":\"git status\"}"
            }),
        };
        assert!(projector
            .project_runtime(
                atomcode_coding::CodingRuntimeEvent::Request(request.clone()),
                "session-without-responder",
            )
            .is_empty());
        let events = projector.project_runtime(
            atomcode_coding::CodingRuntimeEvent::Request(request),
            "session-1",
        );

        let projected = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(projected["approval_id"], approval_id);
        assert_eq!(projected["call_id"], "call-42");
        assert_eq!(projected["reason"], "the exact backend reason");
        assert_eq!(projected["project_rule"]["rule"], "Bash(git status)");
        assert!(projected.get("once").is_none());

        assert!(matches!(
            events.as_slice(),
            [ChatEvent::PermissionRequest {
                session_id,
                call_id,
                tool_name,
                ..
            }] if session_id == "session-1" && call_id == "call-42" && tool_name == "bash"
        ));
        let resolved = projector.project_runtime(
            atomcode_coding::CodingRuntimeEvent::RequestResolved {
                id: 42,
                kind: atomcode_capabilities::tools::APPROVAL_KIND.into(),
            },
            "session-1",
        );
        assert_eq!(
            serde_json::to_value(&resolved[0]).unwrap(),
            serde_json::json!({"type":"permission_resolved","call_id":"call-42","approval_id":approval_id})
        );
    }

    /// An "always allow" on such a call is spent on that call alone, so the card
    /// has to know not to offer one.
    #[test]
    fn a_call_that_needs_its_own_answer_says_so_to_the_client() {
        let routes = crate::permission_bridge::PermissionResponders::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        routes.register("session-1".into(), tx);
        routes.pending_call("session-1", Some("call-1"));
        let mut projector = ChatRuntimeProjector {
            permission_routes: Some(routes),
            ..Default::default()
        };
        let request = atomcode_coding::RuntimeRequest {
            id: 1,
            kind: atomcode_capabilities::tools::APPROVAL_KIND.into(),
            payload: serde_json::json!({
                "call_id": "call-1",
                "tool": "bash",
                "args": "{}",
                "requires_explicit_approval": true,
                "can_edit_command": true,
            }),
        };
        let events = projector.project_runtime(
            atomcode_coding::CodingRuntimeEvent::Request(request),
            "session-1",
        );
        assert_eq!(serde_json::to_value(&events[0]).unwrap()["once"], true);
        assert_eq!(
            serde_json::to_value(&events[0]).unwrap()["can_edit_command"],
            true
        );
    }

    #[test]
    fn native_user_input_resolution_reaches_chat_before_turn_completion() {
        let mut projector = ChatRuntimeProjector::default();
        let events = projector.project_runtime(
            atomcode_coding::CodingRuntimeEvent::RequestResolved {
                id: 77,
                kind: atomcode_capabilities::tools::request_user_input::REQUEST_USER_INPUT_KIND
                    .into(),
            },
            "session-1",
        );
        assert_eq!(
            serde_json::to_value(&events[0]).unwrap(),
            serde_json::json!({"type": "user_input_resolved", "request_id": 77})
        );
        assert!(
            !projector.terminal_seen,
            "answering the question must not finish the turn"
        );
        assert!(projector
            .project_runtime(
                atomcode_coding::CodingRuntimeEvent::RequestResolved {
                    id: 78,
                    kind: "unknown-kind".into()
                },
                "session-1"
            )
            .is_empty());
    }

    #[test]
    fn native_user_input_request_keeps_session_request_and_batch_payload() {
        let mut projector = ChatRuntimeProjector::default();
        let request = atomcode_coding::RuntimeRequest {
            id: 77,
            kind: atomcode_capabilities::tools::request_user_input::REQUEST_USER_INPUT_KIND.into(),
            payload: serde_json::json!({
                "questions": [{
                    "header": "Pick",
                    "question": "Red or blue?",
                    "mode": "single",
                    "options": [{"label": "Red"}, {"label": "Blue"}]
                }]
            }),
        };

        let events = projector.project_runtime(
            atomcode_coding::CodingRuntimeEvent::Request(request),
            "session-1",
        );
        let json = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(json["type"], "user_input_request");
        assert_eq!(json["session_id"], "session-1");
        assert_eq!(json["request_id"], 77);
        assert_eq!(json["questions"][0]["options"][1]["label"], "Blue");
    }

    #[test]
    fn abnormal_completed_turn_reaches_done_with_its_authoritative_reason() {
        for (reason, expected) in [
            (atomcode_kernel::event::StopReason::MaxRounds, "max_rounds"),
            (
                atomcode_kernel::event::StopReason::RepeatLoop,
                "repeat_loop",
            ),
            (
                atomcode_kernel::event::StopReason::ToolLoopDetected,
                "tool_loop_detected",
            ),
            (
                atomcode_kernel::event::StopReason::PolicyDenied,
                "policy_denied",
            ),
        ] {
            let mut projector = ChatRuntimeProjector::default();
            // The page is told of a message the model never had before the turn
            // it had opened ends.
            let withdrawn = projector.project_runtime(
                atomcode_coding::CodingRuntimeEvent::Agent(
                    atomcode_kernel::event::AgentEvent::Rejected {
                        command: "request-1".into(),
                        error: atomcode_kernel::event::CommandError::NotRunning,
                    },
                ),
                "session-1",
            );
            assert_eq!(
                serde_json::to_value(&withdrawn).unwrap(),
                serde_json::json!([{ "type": "input_withdrawn" }])
            );
            let events = projector.project_runtime(
                atomcode_coding::CodingRuntimeEvent::TurnFinished(
                    atomcode_coding::TurnCompletion::Completed {
                        turn_id: 7,
                        reason,
                        snapshot: std::sync::Arc::new(
                            atomcode_kernel::message::SessionSnapshot::new(Vec::new()),
                        ),
                        stats: atomcode_coding::RuntimeTurnStats::default(),
                    },
                ),
                "session-1",
            );

            let done = events
                .iter()
                .find(|event| matches!(event, ChatEvent::Done { .. }))
                .expect("TurnFinished must reach the HTTP terminal event");
            let json = serde_json::to_value(done).unwrap();
            assert_eq!(json["stop_reason"], expected);
        }
    }

    #[test]
    fn automatic_retries_are_diagnostics_instead_of_warnings() {
        let mut projector = ChatRuntimeProjector::default();
        let wire = projector.project_runtime(
            atomcode_coding::CodingRuntimeEvent::Agent(
                atomcode_kernel::event::AgentEvent::ProviderRetry {
                    attempt: 1,
                    max_attempts: 5,
                    backoff_secs: 3,
                    reason: "timeout".into(),
                },
            ),
            "session-1",
        );
        let wire = &wire[0];
        let json = serde_json::to_value(wire).unwrap();
        assert_eq!(json["type"], "provider_retry");
        assert!(json["message"].as_str().unwrap().contains("timeout"));
    }

    #[test]
    fn agent_error_is_diagnostic_until_turn_finished_is_authoritative() {
        let mut projector = ChatRuntimeProjector::default();
        let diagnostic = projector.project_runtime(
            atomcode_coding::CodingRuntimeEvent::Agent(atomcode_kernel::event::AgentEvent::Error {
                message: "provider failed".into(),
                http_status: Some(500),
                code: None,
                retryable: Some(true),
                retry_after_secs: None,
                ends_turn: false,
            }),
            "session-1",
        );
        assert!(matches!(diagnostic.as_slice(), [ChatEvent::Warning { .. }]));

        let terminal = projector.project_runtime(
            atomcode_coding::CodingRuntimeEvent::TurnFinished(
                atomcode_coding::TurnCompletion::Completed {
                    turn_id: 8,
                    reason: atomcode_kernel::event::StopReason::ProviderError,
                    snapshot: std::sync::Arc::new(atomcode_kernel::message::SessionSnapshot::new(
                        Vec::new(),
                    )),
                    stats: atomcode_coding::RuntimeTurnStats::default(),
                },
            ),
            "session-1",
        );
        assert!(matches!(
            terminal.as_slice(),
            [ChatEvent::Done {
                stop_reason: Some(reason),
                message: Some(message),
                ..
            }] if reason == "provider_error" && message.contains("provider failed")
        ));
    }
}

/// Artifact detector for code blocks and HTML in streaming text
struct ArtifactDetector {
    /// Current artifact ID counter
    artifact_counter: usize,
    /// Current state
    state: ArtifactDetectorState,
    /// A trailing partial line that may still turn out to be a code fence.
    /// Models split "```python\n" at any byte, so it is held until the line ends.
    held: String,
    /// Whether the next byte starts a line; a fence can only open or close there.
    at_line_start: bool,
    /// A closing fence ended its block before its line break arrived; that
    /// break belongs to the fence, not to the text after it.
    drop_line_break: bool,
}

#[derive(Debug, Clone)]
enum ArtifactDetectorState {
    /// Normal text output
    Normal,
    /// Inside a code block
    InCodeBlock { id: String },
    /// Inside HTML block (detected by <html>, <!DOCTYPE, or substantial HTML tags)
    InHtml { id: String, content: String },
    /// Inside SVG block (detected by <svg> tag)
    InSvg { id: String, content: String },
}

impl ArtifactDetector {
    fn new() -> Self {
        Self {
            artifact_counter: 0,
            state: ArtifactDetectorState::Normal,
            held: String::new(),
            at_line_start: true,
            drop_line_break: false,
        }
    }

    fn next_id(&mut self) -> String {
        self.artifact_counter += 1;
        format!("artifact_{}", self.artifact_counter)
    }

    /// Map code block language to artifact type for rendering
    fn artifact_type_for_language(language: &str) -> (String, Option<String>) {
        let lang_lower = language.to_lowercase();
        let artifact_type = match lang_lower.as_str() {
            // Mermaid diagrams
            "mermaid" => "mermaid",
            // HTML content
            "html" | "htm" => "html",
            // SVG graphics
            "svg" | "xmlsvg" => "svg",
            // Markdown content
            "markdown" | "md" => "markdown",
            // All other code blocks
            _ => "code",
        };
        let title = if artifact_type == "code" && !language.is_empty() {
            Some(language.to_string())
        } else {
            None
        };
        (artifact_type.to_string(), title)
    }

    /// Process incoming text delta and return events to emit
    fn process(&mut self, text: &str) -> Vec<ChatEvent> {
        let text = if self.drop_line_break && !text.is_empty() {
            self.drop_line_break = false;
            text.strip_prefix('\n').unwrap_or(text)
        } else {
            text
        };
        let mut ready = std::mem::take(&mut self.held);
        ready.push_str(text);
        // A whole marker closes a block at once; only an opening one still has
        // its language to come.
        let in_code = matches!(self.state, ArtifactDetectorState::InCodeBlock { .. });
        let line_start = match ready.rfind('\n') {
            Some(index) => Some(index + 1),
            None => self.at_line_start.then_some(0),
        };
        if let Some(line_start) = line_start {
            let partial_line = &ready[line_start..];
            if Self::may_become_fence(partial_line)
                && !(in_code && partial_line.trim_start_matches(' ').starts_with("```"))
            {
                self.held = ready.split_off(line_start);
            }
        }
        self.process_ready(&ready)
    }

    /// Whether a line that has not ended yet could still be a code fence.
    fn may_become_fence(partial_line: &str) -> bool {
        let marker = partial_line.trim_start_matches(' ');
        partial_line.len() - marker.len() <= 3
            && !partial_line.is_empty()
            && (marker.starts_with("```") || "```".starts_with(marker))
    }

    /// Release a held partial line: nothing more of it is coming before the
    /// next event, so it is whatever it looks like now.
    fn flush(&mut self) -> Vec<ChatEvent> {
        let held = std::mem::take(&mut self.held);
        self.process_ready(&held)
    }

    fn process_ready(&mut self, text: &str) -> Vec<ChatEvent> {
        let mut events = Vec::new();
        let mut remaining = text;
        let mut at_line_start = self.at_line_start;
        if !text.is_empty() {
            self.at_line_start = text.ends_with('\n');
        }

        while !remaining.is_empty() {
            match self.state.clone() {
                ArtifactDetectorState::Normal => {
                    // Check for code block start
                    if let Some((fence_start, content_start, language)) =
                        Self::find_code_fence_start(remaining, at_line_start)
                    {
                        if fence_start > 0 {
                            events.push(ChatEvent::TextDelta {
                                content: remaining[..fence_start].to_string(),
                            });
                        }

                        let (artifact_type, title) = Self::artifact_type_for_language(&language);
                        let id = self.next_id();
                        events.push(ChatEvent::ArtifactStart {
                            id: id.clone(),
                            artifact_type,
                            language: Some(language),
                            title,
                        });

                        self.state = ArtifactDetectorState::InCodeBlock { id };
                        remaining = &remaining[content_start..];
                        at_line_start = true;
                    }
                    // Check for SVG block start (standalone <svg> tag)
                    else if self.is_svg_start(remaining) {
                        let id = self.next_id();
                        events.push(ChatEvent::ArtifactStart {
                            id: id.clone(),
                            artifact_type: "svg".to_string(),
                            language: None,
                            title: None,
                        });
                        events.push(ChatEvent::ArtifactContent {
                            id: id.clone(),
                            content: remaining.to_string(),
                        });

                        self.state = ArtifactDetectorState::InSvg {
                            id,
                            content: remaining.to_string(),
                        };
                        remaining = "";
                    }
                    // Check for HTML block start
                    else if self.is_html_start(remaining) {
                        let id = self.next_id();
                        events.push(ChatEvent::ArtifactStart {
                            id: id.clone(),
                            artifact_type: "html".to_string(),
                            language: None,
                            title: None,
                        });
                        events.push(ChatEvent::ArtifactContent {
                            id: id.clone(),
                            content: remaining.to_string(),
                        });

                        self.state = ArtifactDetectorState::InHtml {
                            id,
                            content: remaining.to_string(),
                        };
                        remaining = "";
                    } else {
                        // Normal text
                        events.push(ChatEvent::TextDelta {
                            content: remaining.to_string(),
                        });
                        remaining = "";
                    }
                }
                ArtifactDetectorState::InCodeBlock { id } => {
                    // Check for code block end
                    if let Some((fence_start, after_fence_line)) =
                        Self::find_code_fence_end(remaining, at_line_start)
                    {
                        if fence_start > 0 {
                            events.push(ChatEvent::ArtifactContent {
                                id: id.clone(),
                                content: remaining[..fence_start].to_string(),
                            });
                        }
                        events.push(ChatEvent::ArtifactEnd { id });
                        self.state = ArtifactDetectorState::Normal;
                        self.drop_line_break = !remaining[..after_fence_line].ends_with('\n');
                        remaining = &remaining[after_fence_line..];
                        at_line_start = true;
                        self.at_line_start |= remaining.is_empty();
                    } else {
                        events.push(ChatEvent::ArtifactContent {
                            id: id.clone(),
                            content: remaining.to_string(),
                        });
                        remaining = "";
                    }
                }
                ArtifactDetectorState::InHtml { id, mut content } => {
                    // Check for HTML end (simple heuristic: </html> or </body>)
                    let trimmed = remaining.trim();
                    if trimmed.ends_with("</html>")
                        || trimmed.ends_with("</HTML>")
                        || trimmed.ends_with("</body>")
                        || trimmed.ends_with("</BODY>")
                    {
                        content.push_str(remaining);
                        events.push(ChatEvent::ArtifactContent {
                            id: id.clone(),
                            content: remaining.to_string(),
                        });
                        events.push(ChatEvent::ArtifactEnd { id });
                        self.state = ArtifactDetectorState::Normal;
                    } else {
                        content.push_str(remaining);
                        events.push(ChatEvent::ArtifactContent {
                            id: id.clone(),
                            content: remaining.to_string(),
                        });
                        self.state = ArtifactDetectorState::InHtml { id, content };
                    }
                    remaining = "";
                }
                ArtifactDetectorState::InSvg { id, mut content } => {
                    // Check for SVG end (</svg> tag)
                    let trimmed = remaining.trim();
                    if trimmed.ends_with("</svg>") || trimmed.ends_with("</SVG>") {
                        content.push_str(remaining);
                        events.push(ChatEvent::ArtifactContent {
                            id: id.clone(),
                            content: remaining.to_string(),
                        });
                        events.push(ChatEvent::ArtifactEnd { id });
                        self.state = ArtifactDetectorState::Normal;
                    } else {
                        content.push_str(remaining);
                        events.push(ChatEvent::ArtifactContent {
                            id: id.clone(),
                            content: remaining.to_string(),
                        });
                        self.state = ArtifactDetectorState::InSvg { id, content };
                    }
                    remaining = "";
                }
            }
        }

        events
    }

    fn find_code_fence_start(text: &str, at_line_start: bool) -> Option<(usize, usize, String)> {
        let mut search_start = 0;
        while let Some(relative_marker_start) = text[search_start..].find("```") {
            let marker_start = search_start + relative_marker_start;
            let line_start = text[..marker_start]
                .rfind('\n')
                .map_or(0, |index| index + 1);
            let indentation = &text[line_start..marker_start];

            if (line_start > 0 || at_line_start)
                && indentation.len() <= 3
                && indentation.chars().all(|ch| ch == ' ')
            {
                let language_start = marker_start + 3;
                let line_end = text[language_start..]
                    .find('\n')
                    .map(|index| language_start + index);
                let language = match line_end {
                    Some(end) => text[language_start..end].trim().to_string(),
                    None => text[language_start..].trim().to_string(),
                };
                let content_start = line_end.map_or(text.len(), |index| index + 1);
                return Some((line_start, content_start, language));
            }

            search_start = marker_start + 3;
        }

        None
    }

    fn find_code_fence_end(text: &str, at_line_start: bool) -> Option<(usize, usize)> {
        let mut search_start = 0;
        while let Some(relative_marker_start) = text[search_start..].find("```") {
            let marker_start = search_start + relative_marker_start;
            let line_start = text[..marker_start]
                .rfind('\n')
                .map_or(0, |index| index + 1);
            let indentation = &text[line_start..marker_start];

            if (line_start > 0 || at_line_start)
                && indentation.len() <= 3
                && indentation.chars().all(|ch| ch == ' ')
            {
                let after_marker = marker_start + 3;
                let line_end = text[after_marker..]
                    .find('\n')
                    .map(|index| after_marker + index);
                let trailing = match line_end {
                    Some(end) => &text[after_marker..end],
                    None => &text[after_marker..],
                };

                if trailing.trim().is_empty() {
                    let after_fence_line = line_end.map_or(text.len(), |index| index + 1);
                    return Some((line_start, after_fence_line));
                }
            }

            search_start = marker_start + 3;
        }

        None
    }

    fn is_html_start(&self, text: &str) -> bool {
        let trimmed = text.trim();
        trimmed.starts_with("<!DOCTYPE html")
            || trimmed.starts_with("<!DOCTYPE HTML")
            || trimmed.starts_with("<html")
            || trimmed.starts_with("<HTML")
    }

    fn is_svg_start(&self, text: &str) -> bool {
        let trimmed = text.trim();
        trimmed.starts_with("<svg") || trimmed.starts_with("<SVG")
    }

    /// Finalize any pending artifact
    fn finish(&mut self) -> Option<ChatEvent> {
        match &self.state {
            ArtifactDetectorState::InCodeBlock { id } => {
                let id = id.clone();
                self.state = ArtifactDetectorState::Normal;
                Some(ChatEvent::ArtifactEnd { id })
            }
            ArtifactDetectorState::InHtml { id, .. } => {
                let id = id.clone();
                self.state = ArtifactDetectorState::Normal;
                Some(ChatEvent::ArtifactEnd { id })
            }
            ArtifactDetectorState::InSvg { id, .. } => {
                let id = id.clone();
                self.state = ArtifactDetectorState::Normal;
                Some(ChatEvent::ArtifactEnd { id })
            }
            ArtifactDetectorState::Normal => None,
        }
    }
}

struct ChatRuntimeProjector {
    approvals: HashMap<u64, (String, String)>,
    permission_routes: Option<permission_bridge::PermissionResponders>,
    summary_location: Option<(PathBuf, String)>,
    summary_count: Option<u64>,
    artifacts: ArtifactDetector,
    live_tools: HashMap<String, (String, std::time::Instant)>,
    total_tokens: usize,
    tool_call_count: usize,
    terminal_reason: Option<atomcode_kernel::event::StopReason>,
    terminal_seen: bool,
    last_error: Option<String>,
}

impl Default for ChatRuntimeProjector {
    fn default() -> Self {
        Self {
            approvals: HashMap::new(),
            permission_routes: None,
            summary_location: None,
            summary_count: None,
            artifacts: ArtifactDetector::new(),
            live_tools: HashMap::new(),
            total_tokens: 0,
            tool_call_count: 0,
            terminal_reason: None,
            terminal_seen: false,
            last_error: None,
        }
    }
}

impl ChatRuntimeProjector {
    fn project_runtime(
        &mut self,
        event: CodingRuntimeEvent,
        permission_session_id: &str,
    ) -> Vec<ChatEvent> {
        use atomcode_coding::runtime::CompactionCompletion;
        use atomcode_coding::TurnCompletion;

        let started = matches!(&event, CodingRuntimeEvent::CompactionStarted { .. });
        let finished = matches!(&event, CodingRuntimeEvent::CompactionFinished { .. });
        let diagnostic = match &event {
            CodingRuntimeEvent::CompactionFinished {
                completion: CompactionCompletion::Completed(outcome),
            } => outcome.diagnostic_message(),
            _ => None,
        };
        if let Some(message) = diagnostic {
            return vec![
                ChatEvent::ContextCompacting { active: false },
                ChatEvent::Warning { message },
            ];
        }
        let committed = matches!(&event,
            CodingRuntimeEvent::CompactionFinished { completion: CompactionCompletion::Completed(outcome) } if outcome.committed);
        if committed {
            if let Some((working_dir, id)) = &self.summary_location {
                if let Some(count) = context_summary_count(working_dir, id) {
                    if self.summary_count != Some(count) {
                        let record = self.summary_count.is_some_and(|before| count > before);
                        self.summary_count = Some(count);
                        return vec![ChatEvent::ContextSummary { count, record }];
                    }
                    return vec![ChatEvent::ContextCompacting { active: false }];
                }
            }
        }
        let mut output = match event {
            CodingRuntimeEvent::Agent(event) => self.project_agent(event),
            CodingRuntimeEvent::RequestResolved { id, kind } => {
                if kind == atomcode_capabilities::tools::APPROVAL_KIND {
                    return self
                        .approvals
                        .remove(&id)
                        .map(|(call_id, approval_id)| ChatEvent::PermissionResolved {
                            call_id,
                            approval_id,
                        })
                        .into_iter()
                        .collect();
                }
                if kind == atomcode_capabilities::tools::request_user_input::REQUEST_USER_INPUT_KIND
                {
                    vec![ChatEvent::UserInputResolved { request_id: id }]
                } else {
                    Vec::new()
                }
            }
            CodingRuntimeEvent::Request(request) => {
                use atomcode_capabilities::tools::{
                    request_user_input::REQUEST_USER_INPUT_KIND, ApprovalRequest, APPROVAL_KIND,
                };

                if request.kind == REQUEST_USER_INPUT_KIND {
                    return vec![ChatEvent::UserInputRequest {
                        session_id: permission_session_id.to_string(),
                        request_id: request.id,
                        payload: request.payload,
                    }];
                }
                if request.kind != APPROVAL_KIND {
                    return Vec::new();
                }
                let project_rule = request
                    .payload
                    .get("project_rule")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok());
                let once = request.payload["requires_explicit_approval"] == true;
                let can_edit_command = request.payload["can_edit_command"] == true;
                let Ok(approval) = serde_json::from_value::<ApprovalRequest>(request.payload)
                else {
                    return Vec::new();
                };
                let Some(approval_id) = self.permission_routes.as_ref().and_then(|routes| {
                    routes.approval_id(permission_session_id, &approval.call_id)
                }) else {
                    return Vec::new();
                };
                self.approvals
                    .insert(request.id, (approval.call_id.clone(), approval_id.clone()));
                vec![ChatEvent::PermissionRequest {
                    session_id: permission_session_id.to_string(),
                    approval_id: Some(approval_id),
                    tool_name: approval.tool,
                    reason: approval
                        .reason
                        .unwrap_or_else(|| t(Msg::WebRequiresApproval).into()),
                    call_id: approval.call_id,
                    arguments: approval.args,
                    allow_all_bash: approval.allow_all_bash,
                    can_edit_command,
                    once,
                    project_rule,
                }]
            }
            // Silent, cache-friendly tool-output folding is invisible transcript
            // maintenance — suppress its mark (mirrors the TUI `silent_tool_fold`).
            CodingRuntimeEvent::CompactionFinished {
                completion: CompactionCompletion::Completed(outcome),
            } if outcome.committed && outcome.is_silent_auto_tool_fold() => Vec::new(),
            CodingRuntimeEvent::CompactionFinished {
                completion: CompactionCompletion::Completed(outcome),
            } if outcome.committed => vec![ChatEvent::Warning {
                message: atomcode_config::i18n::format_compaction_mark(
                    outcome.removed_messages,
                    outcome.estimated_tokens_before,
                    outcome.estimated_tokens_after,
                ),
            }],
            CodingRuntimeEvent::CompactionFinished {
                completion: CompactionCompletion::Completed(outcome),
            } if outcome.is_manual() => {
                self.artifacts
                    .process(&atomcode_config::i18n::format_compaction_noop(
                        outcome.estimated_tokens_before,
                        outcome.estimated_tokens_after,
                        outcome.summary_would_grow(),
                    ))
            }
            CodingRuntimeEvent::CompactionFinished {
                completion:
                    CompactionCompletion::Interrupted {
                        trigger: atomcode_kernel::message::CompactTrigger::Manual { .. },
                        ..
                    },
            } => vec![ChatEvent::Warning {
                message: atomcode_config::i18n::format_compaction_interrupted(),
            }],
            CodingRuntimeEvent::CompactionFinished {
                completion:
                    CompactionCompletion::Failed {
                        trigger: atomcode_kernel::message::CompactTrigger::Manual { .. },
                        error,
                    },
            } => vec![ChatEvent::Error {
                message: t(Msg::WebCompactFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            }],
            CodingRuntimeEvent::TurnFinished(TurnCompletion::Completed {
                turn_id,
                reason,
                snapshot,
                stats,
                ..
            }) => {
                if self.terminal_seen {
                    return Vec::new();
                }
                self.terminal_seen = true;
                self.terminal_reason = Some(reason);
                // A mobile host reports the last finished turn from `/health`; this
                // is the one place that knows the reason and has the snapshot.
                crate::turn_outcome::record_completed(
                    reason,
                    &snapshot,
                    Some(permission_session_id),
                    stats.tool_call_count,
                    stats.duration,
                );
                if let Some(usage) = stats.last_usage.as_ref() {
                    self.total_tokens = (usage.tokens.prompt + usage.tokens.completion) as usize;
                }
                self.tool_call_count = self.tool_call_count.max(stats.tool_call_count);
                let stats = TurnStatsWire {
                    turn_id: Some(session_turn_id(&snapshot, turn_id)),
                    ..stats.into()
                };

                let mut events = Vec::new();
                events.extend(self.artifacts.flush());
                if let Some(event) = self.finish() {
                    events.push(event);
                }
                events.push(ChatEvent::Done {
                    tokens: self.total_tokens,
                    tool_calls: self.tool_call_count,
                    session_id: permission_session_id.to_string(),
                    stats: Some(stats),
                    stop_reason: Some(stop_reason_wire(reason).to_string()),
                    message: self.last_error.clone(),
                });
                if reason == atomcode_kernel::event::StopReason::Cancelled {
                    // Legacy clients still understand `stopped`; typed clients latch
                    // the authoritative `done(cancelled)` emitted immediately before it.
                    events.push(ChatEvent::Stopped);
                }
                events
            }
            CodingRuntimeEvent::TurnFinished(TurnCompletion::SnapshotUnavailable {
                reason,
                error,
                stats,
                ..
            }) => {
                if self.terminal_seen {
                    return Vec::new();
                }
                self.terminal_seen = true;
                self.terminal_reason = Some(reason);
                self.last_error = Some(error.message.clone());
                crate::turn_outcome::record_failed(
                    reason,
                    Some(error.message.clone()),
                    Some(permission_session_id),
                    stats.tool_call_count,
                    stats.duration,
                );
                let mut events = Vec::new();
                events.extend(self.artifacts.flush());
                if let Some(event) = self.finish() {
                    events.push(event);
                }
                events.push(ChatEvent::Error {
                    message: error.message,
                });
                events
            }
            CodingRuntimeEvent::ControllerWarning(message) => {
                vec![ChatEvent::Warning { message }]
            }
            CodingRuntimeEvent::PersistenceWarning(message) => {
                vec![ChatEvent::PersistenceWarning { message }]
            }
            CodingRuntimeEvent::CompactionStarted { .. }
            | CodingRuntimeEvent::CompactionFinished { .. }
            | CodingRuntimeEvent::RuntimeStopped(_)
            | CodingRuntimeEvent::ModeChanged { .. }
            | CodingRuntimeEvent::Reconfiguring { .. }
            | CodingRuntimeEvent::Reconfigured { .. }
            | CodingRuntimeEvent::ProviderChanged { .. }
            | CodingRuntimeEvent::ProviderUnavailable { .. }
            | CodingRuntimeEvent::SessionNamed { .. }
            | CodingRuntimeEvent::SessionChanged(_)
            | CodingRuntimeEvent::WorkingDirectoryChanged(_)
            | CodingRuntimeEvent::GoalChanged(_)
            | CodingRuntimeEvent::LoopChanged(_)
            | CodingRuntimeEvent::UndoFinished(_)
            | CodingRuntimeEvent::ContextStatsRefreshed(_)
            | CodingRuntimeEvent::SnapshotRestoreFinished { .. }
            | CodingRuntimeEvent::ProviderReloadFinished(_)
            | CodingRuntimeEvent::ProviderDeactivationFinished(_) => Vec::new(),
            _ => Vec::new(),
        };
        if started || finished {
            output.insert(0, ChatEvent::ContextCompacting { active: started });
        }
        output
    }

    fn project_agent(&mut self, event: atomcode_kernel::event::AgentEvent) -> Vec<ChatEvent> {
        use atomcode_kernel::event::AgentEvent as Agent;

        match event {
            Agent::TextDelta(text) => self.artifacts.process(&text),
            event => {
                let mut events = self.artifacts.flush();
                events.extend(self.project_agent_event(event));
                events
            }
        }
    }

    fn project_agent_event(&mut self, event: atomcode_kernel::event::AgentEvent) -> Vec<ChatEvent> {
        use atomcode_kernel::event::AgentEvent as Agent;

        match event {
            Agent::Reasoning(content) => vec![ChatEvent::ReasoningDelta { content }],
            Agent::ToolBatchStarted { calls, .. } => {
                vec![ChatEvent::ToolBatchStarted { calls }]
            }
            Agent::ToolStarted { call } => self.project_tool_started(call),
            Agent::ToolProgress { call_id, message } => {
                if let Some(progress) = message.strip_prefix('\u{1e}') {
                    vec![ChatEvent::ToolProgress {
                        id: call_id,
                        progress: progress.to_string(),
                    }]
                } else {
                    vec![ChatEvent::ToolOutputChunk { chunk: message }]
                }
            }
            Agent::ToolResult { result } => {
                let (name, started) = self
                    .live_tools
                    .remove(&result.call_id)
                    .unwrap_or_else(|| ("tool".into(), std::time::Instant::now()));
                vec![ChatEvent::ToolCallResult {
                    id: result.call_id,
                    diff_stats: edit_diff_stats(Some(&name), &result.content, result.is_error),
                    name,
                    output: result.content,
                    images: result.images.into_iter().map(ImageData::from).collect(),
                    success: !result.is_error,
                    duration_ms: started.elapsed().as_millis() as u64,
                }]
            }
            Agent::Usage(meta) => {
                let prompt = meta.tokens.prompt as usize;
                let completion = meta.tokens.completion as usize;
                let total = prompt + completion;
                self.total_tokens = total;
                vec![ChatEvent::TokenUsage {
                    prompt,
                    completion,
                    total,
                }]
            }
            Agent::Error {
                message, retryable, ..
            } => {
                let message = shown_error(message, retryable);
                self.last_error = Some(message.clone());
                // Agent errors are diagnostics until the runtime emits TurnFinished.
                // Emitting a terminal HTTP error here would create Error + Done for one turn.
                vec![ChatEvent::Warning { message }]
            }
            Agent::Warning(message) | Agent::Hint(message) => vec![ChatEvent::Warning { message }],
            Agent::ProviderRetry {
                attempt,
                max_attempts,
                backoff_secs,
                reason,
            } => vec![ChatEvent::ProviderRetry {
                message: t(Msg::ApiErrorRetrying {
                    reason: &reason,
                    seconds: backoff_secs,
                    attempt,
                    max: max_attempts,
                })
                .into_owned(),
            }],
            // The reply goes on by itself: nothing to tell.
            Agent::OutputTruncationRecovery { .. } | Agent::StreamRecovery { .. } => Vec::new(),
            Agent::PolicyIntervention { intervention } => {
                vec![ChatEvent::PolicyIntervention {
                    intervention_id: intervention.id,
                    code: intervention.code,
                    actions: intervention.actions,
                }]
            }
            Agent::RateLimited {
                reset_at_display,
                reset_label,
                secs_until_reset,
                auto_resuming,
                server_message,
            } => vec![ChatEvent::RateLimited {
                reset_at_display,
                reset_label,
                secs_until_reset,
                auto_resuming,
                server_message,
            }],
            Agent::TurnStarted { .. } => vec![ChatEvent::TurnStarted],
            Agent::InternalContinuation { origin } => vec![ChatEvent::InternalRound { origin }],
            // The request's own message: those sent after it are answered by
            // `run_chat_turn_v2`.
            Agent::Rejected { .. } => vec![ChatEvent::InputWithdrawn],
            Agent::ToolCallStreaming { .. }
            | Agent::ToolBatchCompleted { .. }
            | Agent::Request { .. }
            | Agent::Snapshot { .. }
            | Agent::TurnComplete { .. }
            | Agent::Cancelled
            | Agent::Steered { .. }
            | Agent::CompactionStarted { .. }
            | Agent::Compacted { .. }
            | Agent::CompactionFailed { .. } => Vec::new(),
            _ => Vec::new(),
        }
    }

    fn project_tool_started(&mut self, call: atomcode_kernel::tool::ToolCall) -> Vec<ChatEvent> {
        self.tool_call_count += 1;
        self.live_tools.insert(
            call.id.clone(),
            (call.name.clone(), std::time::Instant::now()),
        );
        let mut events = vec![ChatEvent::ToolCallStarted {
            id: call.id,
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        }];

        if call.name == "create_file" || call.name == "edit_file" {
            if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments) {
                if let Some(path) = args.get("file_path").and_then(|value| value.as_str()) {
                    let artifact_type = if path.ends_with(".html") || path.ends_with(".htm") {
                        "html"
                    } else if path.ends_with(".svg") {
                        "svg"
                    } else {
                        ""
                    };
                    if !artifact_type.is_empty() {
                        if let Some(content) = args.get("content").and_then(|value| value.as_str())
                        {
                            let id = format!("file-{}", uuid::Uuid::new_v4());
                            let title = PathBuf::from(path)
                                .file_name()
                                .map(|name| name.to_string_lossy().to_string());
                            events.push(ChatEvent::ArtifactStart {
                                id: id.clone(),
                                artifact_type: artifact_type.to_string(),
                                language: Some("html".to_string()),
                                title,
                            });
                            events.push(ChatEvent::ArtifactContent {
                                id: id.clone(),
                                content: content.to_string(),
                            });
                            events.push(ChatEvent::ArtifactEnd { id });
                        }
                    }
                }
            }
        }

        events
    }

    fn finish(&mut self) -> Option<ChatEvent> {
        self.artifacts.finish()
    }

    /// What to say when the runtime went away without ending the turn.
    ///
    /// The runtime's own error, when it said one: a runtime that could not
    /// start (the session in use by another atomcode, say) reports why as a
    /// non-terminal error, which is shown only as a warning — and the generic
    /// line stood in red over the real reason.
    fn unterminated_reason(&mut self) -> String {
        self.last_error
            .take()
            .unwrap_or_else(|| t(Msg::WebCodingRuntimeEventStreamClosedBefore).into())
    }
}

/// POST /chat - Stream chat response with SSE
async fn chat_stream(
    State(state): State<AppState>,
    axum::Extension(client_mode): axum::Extension<SessionMode>,
    Json(mut req): Json<ChatRequest>,
) -> axum::response::Response {
    // Parse session UUID for telemetry scope
    let session_uuid = req
        .session_id
        .as_deref()
        .and_then(|s| uuid::Uuid::parse_str(s).ok());

    // Use current project working directory if not specified
    if req.working_dir.is_none() {
        let project = state.project.read().await;
        // isolated_workspace without an explicit dir mirrors POST /sessions: the
        // generated UUID is both the session id and the subdir name under the
        // current project dir, so the agent's relative-path artifacts land in
        // the isolated directory instead of the workspace root.
        let isolated = req.isolated_workspace.unwrap_or(false);
        if isolated {
            let id = uuid::Uuid::new_v4().to_string();
            let dir = project.working_dir.join(&id);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                return (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    axum::Json(serde_json::json!({
                        "error": t(Msg::WebFailedCreateIsolatedWorkspaceDir { error: &e.to_string() }).into_owned()
                    })),
                )
                    .into_response();
            }
            // Persist session metadata the same way POST /sessions does, so the
            // native runtime can resolve the session from the project bucket.
            let manager = atomcode_capabilities::session::SessionManager::for_project(
                &dir,
                &atomcode_coding::config::product_dirs_from_env(),
            );
            let lease = match manager.acquire_lease(&id) {
                Ok(lease) => lease,
                Err(e) => {
                    return (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        axum::Json(serde_json::json!({
                            "error": t(Msg::WebFailedCreateSession2 { error: &e.to_string() }).into_owned()
                        })),
                    )
                        .into_response();
                }
            };
            let now = atomcode_capabilities::session::now_ms();
            let mut meta =
                atomcode_capabilities::session::SessionMeta::new(&id, dir.to_string_lossy(), now);
            meta.owner = atomcode_capabilities::session::StorageOwner::Native;
            let snapshot = atomcode_kernel::message::SessionSnapshot::new(Vec::new());
            let presentation = atomcode_capabilities::session::PresentationFile::default();
            if let Err(e) =
                manager.commit_native_import(&lease, Some(&snapshot), Some(&presentation), &meta)
            {
                return (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    axum::Json(serde_json::json!({
                        "error": t(Msg::WebFailedSaveSession2 { error: &e.to_string() }).into_owned()
                    })),
                )
                    .into_response();
            }
            drop(lease);
            req.session_id = Some(id);
            req.working_dir = Some(dir);
        } else {
            req.working_dir = Some(project.working_dir.clone());
        }
    }

    let admission = match state
        .active_chats
        .admit(req.session_id.as_deref(), req.request_id.as_deref())
        .await
    {
        Ok(admission) => admission,
        Err(error) => {
            let (code, message) = match error {
                ActiveChatAdmissionError::SessionBusy => {
                    ("session_busy", t(Msg::WebSessionAlreadyActiveChatOperation))
                }
                ActiveChatAdmissionError::RequestBusy => (
                    "request_busy",
                    t(Msg::WebRequestIdAlreadyActiveChatOperation),
                ),
            };
            return (
                StatusCode::CONFLICT,
                Json(ApiError {
                    success: false,
                    error: message.to_string(),
                    code: Some(code.to_string()),
                    retryable: Some(true),
                }),
            )
                .into_response();
        }
    };

    let (tx, rx) = mpsc::unbounded_channel::<ChatEvent>();
    let operation_id = admission.operation_id;
    let cancel_token = admission.cancellation;

    // Clone state for the spawned task
    let active_chats = state.active_chats.clone();
    let telemetry = state.telemetry.clone();
    let pending_permissions = state.pending_permissions.clone();
    let pending_user_inputs = state.pending_user_inputs.clone();
    let interactive_permission =
        client_interactive_permission(client_mode, state.enforce_token, &state.bind_host);
    // The WebUI and VS Code clients implement the typed `/chat/user-input`
    // answer endpoint (same trust conditions as interactive permission).
    // Only clients that implement the typed `/chat/user-input` answer endpoint
    // get a responder. The WebUI always does; VS Code clients must declare it
    // per request so an older extension (which never answers) degrades to a
    // `Value::Null` answer immediately instead of idling out the fallback
    // timeout on every question.
    let interactive_user_input = chat_user_input_interactive(
        client_mode,
        state.enforce_token,
        &state.bind_host,
        req.interactive_user_input,
    );

    // Build CurrentContext for the spawned task (task_local doesn't auto-propagate across spawn)
    // Use the request's working_dir to detect repo_origin dynamically (not the
    // startup-time cached value), because the user may switch projects via /cd.
    let chat_repo_origin = detect_repo_origin(
        req.working_dir
            .as_deref()
            .unwrap_or_else(|| std::path::Path::new(".")),
    );
    let ctx_for_task = CurrentContext {
        mode: Some(client_mode),
        repo_origin: Some(chat_repo_origin),
        session_id: session_uuid,
        ..CurrentContext::current()
    };

    let chat_session_id = session_uuid.map(|u| u.to_string()).unwrap_or_default();
    let cleanup_op = operation_id.clone();
    let cleanup_chats = active_chats.clone();
    let inner_event_tx = tx.clone();
    let terminal_sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let inner_terminal_sent = terminal_sent.clone();

    tokio::spawn(async move {
        let inner = tokio::spawn(async move {
            CurrentContext::scope(ctx_for_task, || async move {
                process_chat_request(
                    req,
                    inner_event_tx,
                    cancel_token,
                    operation_id,
                    active_chats,
                    telemetry,
                    pending_permissions,
                    pending_user_inputs,
                    interactive_permission,
                    interactive_user_input,
                    inner_terminal_sent,
                )
                .await
            })
            .await
        });
        finalize_chat_task(
            inner,
            &tx,
            &cleanup_chats,
            &cleanup_op,
            &chat_session_id,
            &terminal_sent,
        )
        .await;
    });

    // Track active SSE connections for idle timeout using a Drop guard
    // to ensure decrement happens even if the client disconnects abruptly.
    let active_conns = state.active_connections.clone();
    active_conns.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    let stream = chat_response_events(rx, live_api::chat_startup_advisories()).map(|event| {
        let json = serde_json::to_string(&event).unwrap_or_default();
        Ok::<_, std::convert::Infallible>(axum::response::sse::Event::default().data(json))
    });

    // The guard must outlive the stream. We achieve this by chaining a final
    // item that captures the guard — when the stream is dropped (client disconnect
    // or natural end), the guard's Drop fires and decrements the counter.
    let conn_guard = SseConnectionGuard(active_conns);
    let guarded_stream = stream.chain(futures::stream::once(async move {
        drop(conn_guard); // explicitly drop to decrement
                          // This event is never actually sent because the stream ends here
        Ok(axum::response::sse::Event::default().comment("bye"))
    }));

    Sse::new(guarded_stream)
        .keep_alive(
            axum::response::sse::KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response()
}

fn chat_response_events(
    receiver: mpsc::UnboundedReceiver<ChatEvent>,
    advisories: &live_api::StartupAdvisories,
) -> impl futures::Stream<Item = ChatEvent> + '_ {
    UnboundedReceiverStream::new(receiver).filter_map(move |event| {
        futures::future::ready(match event {
            ChatEvent::StartupAdvisory {
                project_bucket,
                session_id,
                message,
            } => {
                if advisories.already_shown((project_bucket, session_id), &message) {
                    None
                } else {
                    Some(ChatEvent::Warning { message })
                }
            }
            event => Some(event),
        })
    })
}

/// Await the inner chat task, translating its outcome into SSE events and
/// always calling `active_chats.complete()` afterwards — even on panic.
async fn finalize_chat_task(
    inner: tokio::task::JoinHandle<anyhow::Result<()>>,
    event_tx: &mpsc::UnboundedSender<ChatEvent>,
    cleanup_chats: &ActiveChatRegistry,
    cleanup_operation_id: &str,
    requested_session_id: &str,
    terminal_sent: &std::sync::atomic::AtomicBool,
) {
    match inner.await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            let _ = event_tx.send(ChatEvent::Error {
                message: e.to_string(),
            });
        }
        Err(join_error) => {
            tracing::error!(
                operation_id = cleanup_operation_id,
                error = %join_error,
                cancelled = join_error.is_cancelled(),
                "chat task failed"
            );
            let _ = event_tx.send(ChatEvent::Error {
                message: t(Msg::WebChatTaskFailed).into(),
            });
            if !terminal_sent.swap(true, std::sync::atomic::Ordering::AcqRel) {
                let session_id = cleanup_chats
                    .session_id(cleanup_operation_id)
                    .await
                    .unwrap_or_else(|| requested_session_id.to_string());
                let _ = event_tx.send(ChatEvent::Done {
                    tokens: 0,
                    tool_calls: 0,
                    session_id,
                    stats: None,
                    stop_reason: Some("internal_error".into()),
                    message: Some(t(Msg::WebChatTaskFailed).into()),
                });
            }
        }
    }
    cleanup_chats.complete(cleanup_operation_id).await;
}

/// Outcome of resolving which session a `/chat` request continues.
#[derive(Debug)]
struct ChatSessionResolution {
    /// Canonical session id (newly allocated for a fresh chat).
    session_id: String,
    /// Initial messages loaded from the session (empty for a fresh chat).
    initial_messages: Vec<atomcode_kernel::message::Message>,
    /// Whether this is a brand-new session (no persisted aggregate).
    is_new_session: bool,
    /// Effective working dir the turn runs in: the session's own home when the
    /// session was continued from another workspace bucket, otherwise the
    /// request's working dir.
    effective_working_dir: std::path::PathBuf,
}

/// Resolve the session a `/chat` request continues. Bucket-scoped lookup is
/// tried first (the common same-workspace case); on a miss the global resolver
/// locates the session's real bucket so a session created under a different
/// workspace folder (different bucket) can still be continued instead of
/// failing with "not found in project bucket". When the session lives in
/// another bucket, the effective working dir is redirected to the session's own
/// home so the runtime keeps persisting the session in its original bucket
/// rather than the currently open workspace's bucket.
fn resolve_chat_session(
    working_dir: &std::path::Path,
    session_id: Option<&str>,
) -> anyhow::Result<ChatSessionResolution> {
    let Some(session_id_str) = session_id else {
        return Ok(ChatSessionResolution {
            session_id: uuid::Uuid::new_v4().to_string(),
            initial_messages: Vec::new(),
            is_new_session: true,
            effective_working_dir: working_dir.to_path_buf(),
        });
    };
    let project_bucket = NativeSessionManager::project_hash(
        working_dir,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let session = match crate::legacy_convert::load_catalog_session_view_in_project(
        &project_bucket,
        session_id_str,
    )? {
        Some(session) => session,
        None => {
            let resolved = resolve_session_by_id(session_id_str)
                .map_err(|error| {
                    anyhow::anyhow!(t(Msg::WebSessionNotResolved {
                        session_id_str: &format!("{:?}", session_id_str),
                        error: &error.to_string()
                    }))
                })?
                .ok_or_else(|| {
                    anyhow::anyhow!(t(Msg::WebSessionNotFoundProjectBucket {
                        session_id_str: &format!("{:?}", session_id_str),
                        project_bucket: &project_bucket.to_string()
                    }))
                })?;
            let session = crate::legacy_convert::load_catalog_session_view_in_project(
                &resolved.project_hash,
                &resolved.meta.id,
            )?
            .ok_or_else(|| {
                anyhow::anyhow!(t(Msg::WebSessionResolvedBucketNotLoaded {
                    id: &format!("{:?}", resolved.meta.id),
                    project_hash: &resolved.project_hash.to_string()
                }))
            })?;
            return Ok(ChatSessionResolution {
                session_id: session.meta.id,
                initial_messages: session.snapshot.messages,
                is_new_session: false,
                effective_working_dir: resolved.meta.working_dir.clone(),
            });
        }
    };
    Ok(ChatSessionResolution {
        session_id: session.meta.id,
        initial_messages: session.snapshot.messages,
        is_new_session: false,
        effective_working_dir: working_dir.to_path_buf(),
    })
}

/// Process a chat request and stream events
async fn process_chat_request(
    req: ChatRequest,
    event_tx: mpsc::UnboundedSender<ChatEvent>,
    cancel_token: CancellationToken,
    operation_id: String,
    active_chats: ActiveChatRegistry,
    telemetry: Arc<Telemetry>,
    pending_permissions: permission_bridge::PermissionResponders,
    pending_user_inputs: permission_bridge::UserInputResponders,
    interactive_permission: bool,
    interactive_user_input: bool,
    terminal_sent: Arc<std::sync::atomic::AtomicBool>,
) -> anyhow::Result<()> {
    let approval_mode = effective_chat_approval_mode(req.approval_mode);
    // Load config
    let config = api_config::load_config().map_err(anyhow::Error::msg)?;
    atomcode_config::proxy::apply_process_proxy_config(&config.network.proxy);
    atomcode_config::proxy::set_model_proxy(&config.network.model_proxy);

    // Determine the unified model selection. CodingPlan/new-schema selections live in
    // `[models.*]`, not the retired per-model `[providers.*]` projection.
    let (provider_name, provider_config) = resolve_chat_provider(&config, req.provider)?;
    // The provider config's existence is validated above; the native runtime
    // builds (and validates) its own kernel provider for the actual turn and
    // surfaces a clean error there. No core-provider preflight is needed — the
    // VL preprocessor builds its own session-bound provider (see
    // `preprocess_image_caption`), so nothing here consumes `core::provider`.
    let _ = event_tx.send(ChatEvent::RuntimeInfo {
        provider: provider_name.clone(),
        model: provider_config.model.clone(),
    });

    // Get working directory
    let mut working_dir = req
        .working_dir
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    // Remember the request's working dir so the cross-bucket redirect below can
    // be detected when refreshing the telemetry repo_origin.
    let requested_working_dir = working_dir.clone();

    // Resolve which session this turn continues. Bucket-scoped lookup first (the
    // common same-workspace case); on a miss, fall back to the global resolver
    // so a session created under a different workspace folder (different bucket)
    // can still be continued from here instead of failing with "not found in
    // project bucket". A cross-bucket hit redirects the turn's working dir to
    // the session's own home so the runtime keeps persisting the session in its
    // original bucket.
    let ChatSessionResolution {
        session_id,
        initial_messages,
        is_new_session,
        effective_working_dir,
    } = resolve_chat_session(&requested_working_dir, req.session_id.as_deref())?;
    working_dir = effective_working_dir;
    active_chats
        .bind_session(&operation_id, &session_id)
        .await?;

    // Key used to route interactive permission decisions back to this turn's
    // decider. We use the *actual* session id (not req.session_id, which may be
    // empty for brand-new chats and would collide across concurrent new
    // sessions). Both the responder registration AND the emitted
    // `permission_request` SSE event use this same key.
    let perm_session_key = session_id.clone();

    // The kernel-native buffer is the live transport (cold summaries inline as
    // synthetic messages); persisted history was loaded from the native session view
    // above. The native runtime owns turn boundaries — no daemon-side turn tracker.
    let conversation = Arc::new(tokio::sync::Mutex::new(initial_messages));
    // Keep the original images in the persisted/display conversation, but preprocess the
    // runtime caption first when the active model is text-only. `run_chat_turn_v2` detects
    // the marker and omits the already-described image bytes from the kernel input.
    {
        use atomcode_kernel::message::{ImageContent, Message};

        let images: Vec<ImageContent> = req
            .images
            .iter()
            .map(|i| {
                // Downscale/re-encode oversized attachments before they enter the
                // conversation (a big image is re-sent every turn — see image_normalize).
                let (media_type, data) =
                    atomcode_capabilities::image_normalize::normalize_image_base64(
                        &i.media_type,
                        &i.data,
                    );
                ImageContent { media_type, data }
            })
            .collect();
        let caption = live_api::preprocess_image_caption(
            &config,
            provider_config.accepts_images(),
            &working_dir,
            telemetry.clone(),
            Some(&session_id),
            &req.message,
            &images,
        );
        let runtime_text = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => req.message.clone(),
            result = caption => result?,
        };
        publish_chat_session_assignment(&working_dir, &session_id, is_new_session, &event_tx)?;

        let mut conv = conversation.lock().await;
        if images.is_empty() {
            conv.push(Message::user(runtime_text));
        } else {
            conv.push(Message::user_with_images(runtime_text, images));
        }
    }
    // Explicit approval (including a plugin starting a turn) can arrive in any mode.
    let registered_permission_responder = interactive_permission;
    // Native runtime observations stay native until this daemon driver projects
    // them to the HTTP ChatEvent wire model.
    let (runtime_event_tx, mut runtime_event_rx) = mpsc::unbounded_channel();

    // Check if session was stopped before we started the turn loop.
    // If so, save the current conversation (session messages + user message)
    // and return so the user can resume from this point later.
    if active_chats.was_stopped(&operation_id).await {
        // Save what we have — align with TUI behaviour: a stopped
        // conversation should still be resumable via /resume.
        {
            let conv = conversation.lock().await;
            let snapshot = atomcode_kernel::message::SessionSnapshot::new(conv.clone());
            if let Err(e) = crate::legacy_convert::persist_pre_runtime_terminal(
                &working_dir,
                &session_id,
                &snapshot,
            ) {
                eprintln!(
                    "{}",
                    t(Msg::WebWarningFailedSaveNativeSessionAfter {
                        error: &e.to_string()
                    })
                );
            }
        }
        let _ = event_tx.send(ChatEvent::Stopped);
        // Turn never ran — the turn task (which registers the responder) never
        // spawned, so this is a defensive no-op cleanup for interactive modes.
        if registered_permission_responder {
            pending_permissions.unregister(&perm_session_key);
        }
        pending_user_inputs.unregister_session(&perm_session_key);
        return Ok(());
    }

    // Capture CurrentContext so the inner spawn inherits mode/repo_origin/session_id.
    // The cross-bucket continuation redirect above moves the turn to the
    // session's own home directory; refresh repo_origin so telemetry for the
    // turn reflects the repo the runtime actually executes in, not the request's
    // workspace.
    let mut tel_ctx = CurrentContext::current();
    if working_dir != requested_working_dir {
        tel_ctx.repo_origin = Some(detect_repo_origin(&working_dir));
    }

    let summary_baseline = context_summary_count(&working_dir, &perm_session_key);
    if let Some(count) = summary_baseline {
        let _ = event_tx.send(ChatEvent::ContextSummary {
            count,
            record: false,
        });
    }
    // Run turn(s) in a background task on the native kernel stack; the
    // downstream native-event → ChatEvent projector shapes the HTTP stream.
    {
        let mut runtime_cfg =
            live_api::chat_runtime_config(&config, &provider_name, &working_dir, telemetry.clone());
        if let Some(effort) = req.reasoning_effort.as_deref() {
            if effort != "default" {
                atomcode_config::mode_models::validate_binding(
                    &config,
                    &atomcode_config::mode_models::ModeModelBinding {
                        model: Some(provider_name.clone()),
                        reasoning_effort: Some(effort.into()),
                    },
                )?;
            }
            runtime_cfg.reasoning_effort = if effort == "default" {
                None
            } else {
                Some(effort.into())
            };
        }
        // /chat already carries an explicit selection, including temporary overrides.
        // Initialize its mode before startup so idempotent SetMode does not replace it.
        runtime_cfg.initial_mode = match approval_mode {
            crate::approval_mode::ApprovalMode::Plan => atomcode_coding::RuntimeMode::Plan,
            crate::approval_mode::ApprovalMode::Auto => atomcode_coding::RuntimeMode::Auto,
            crate::approval_mode::ApprovalMode::AcceptEdits => {
                atomcode_coding::RuntimeMode::AcceptEdits
            }
            _ => atomcode_coding::RuntimeMode::Build,
        };
        runtime_cfg.dangerously_skip_permissions = approval_mode
            == crate::approval_mode::ApprovalMode::Auto
            || (approval_mode == crate::approval_mode::ApprovalMode::Build
                && !interactive_permission);
        // Interactive approval: route /chat/permission decisions to the native runtime
        // request waiting for this turn.
        let perm_rx = if registered_permission_responder {
            let (tx, rx) = mpsc::unbounded_channel::<permission_bridge::ChatPermission>();
            pending_permissions.register(perm_session_key.clone(), tx);
            Some(rx)
        } else {
            None
        };
        let conv = conversation.clone();
        let cancel = cancel_token.clone();
        let runtime_session_id = perm_session_key.clone();
        let runtime_user_inputs = pending_user_inputs.clone();
        let runtime_permission_routes = pending_permissions.clone();
        tokio::spawn(async move {
            CurrentContext::scope(tel_ctx, || async move {
                live_api::run_chat_turn_v2(
                    active_chats,
                    operation_id,
                    runtime_session_id,
                    conv,
                    runtime_event_tx,
                    cancel,
                    runtime_cfg,
                    perm_rx,
                    runtime_permission_routes,
                    if interactive_user_input {
                        Some(runtime_user_inputs)
                    } else {
                        None
                    },
                    approval_mode,
                )
                .await;
            })
            .await;
        });
    }

    let mut projector = ChatRuntimeProjector {
        permission_routes: Some(pending_permissions.clone()),
        summary_location: Some((working_dir.clone(), perm_session_key.clone())),
        summary_count: summary_baseline,
        ..Default::default()
    };
    let project_bucket = NativeSessionManager::project_hash(
        &working_dir,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    while let Some(event) = runtime_event_rx.recv().await {
        let event = match event {
            live_api::ChatTurnEvent::Runtime(event) => event,
            live_api::ChatTurnEvent::Steered(client_input_id) => {
                let _ = event_tx.send(ChatEvent::Steered { client_input_id });
                continue;
            }
            live_api::ChatTurnEvent::SteerWithdrawn(client_input_id) => {
                let _ = event_tx.send(ChatEvent::SteerWithdrawn { client_input_id });
                continue;
            }
            live_api::ChatTurnEvent::StartupAdvisory(message) => {
                let _ = event_tx.send(ChatEvent::StartupAdvisory {
                    project_bucket: project_bucket.clone(),
                    session_id: perm_session_key.clone(),
                    message,
                });
                continue;
            }
        };
        for chat_event in projector.project_runtime(event, &perm_session_key) {
            // Handing the request to the client is the moment the turn stops
            // progressing until somebody answers — that is what `/health` reports
            // as `pending_approvals`, and what a phone announces.
            if matches!(chat_event, ChatEvent::PermissionRequest { .. }) {
                pending_permissions.mark_requested(&perm_session_key);
            }
            // Withdrawn, or answered by a switch to Auto: nobody is waited for.
            if matches!(chat_event, ChatEvent::PermissionResolved { .. }) {
                pending_permissions.mark_resolved(&perm_session_key);
            }
            if matches!(chat_event, ChatEvent::Done { .. }) {
                terminal_sent.store(true, std::sync::atomic::Ordering::Release);
                if let Some(reason) = projector.terminal_reason {
                    attention::turn_ended(&working_dir, &perm_session_key, reason);
                }
            }
            let _ = event_tx.send(chat_event);
        }
    }

    // A closed producer is not success by itself. Only the native runtime's
    // TurnFinished event can authorize `done`.
    if !projector.terminal_seen {
        if let Some(event) = projector.finish() {
            let _ = event_tx.send(event);
        }
        let _ = event_tx.send(ChatEvent::Error {
            message: projector.unterminated_reason(),
        });
    }

    // The native runtime owns turn boundaries, mid-turn cancel cleanup
    // (`backfill_cancelled_tool_results`), and terminal persistence via its
    // SnapshotHook + the authoritative terminal snapshot written back into the
    // kernel buffer. The daemon buffer is a display/transport projection only and is
    // never written back here, so no post-turn cancel bookkeeping or image restore is
    // needed — the kernel terminal snapshot is authoritative.

    // Turn finished (the forwarding loop above exits when runtime_event_rx closes).
    // Drop the permission
    // registration so it doesn't leak. Only registered in interactive prompt modes.
    if registered_permission_responder {
        pending_permissions.unregister(&perm_session_key);
    }
    pending_user_inputs.unregister_session(&perm_session_key);
    Ok(())
}

/// Publish a `/chat` session identity only after a newly allocated native
/// aggregate is durable. Existing sessions already crossed this boundary when
/// they were loaded above. Keeping persistence and notification in one helper
/// prevents clients from binding an id that a later request cannot resume.
fn publish_chat_session_assignment(
    working_dir: &std::path::Path,
    session_id: &str,
    is_new_session: bool,
    event_tx: &mpsc::UnboundedSender<ChatEvent>,
) -> anyhow::Result<()> {
    if is_new_session {
        let manager = NativeSessionManager::for_project(
            working_dir,
            &atomcode_coding::config::product_dirs_from_env(),
        );
        let lease = manager.acquire_lease(session_id)?;
        let now = atomcode_capabilities::session::now_ms();
        let mut meta = atomcode_capabilities::session::SessionMeta::new(
            session_id,
            working_dir.to_string_lossy(),
            now,
        );
        meta.owner = atomcode_capabilities::session::StorageOwner::Native;
        manager.commit_native_import(
            &lease,
            Some(&atomcode_kernel::message::SessionSnapshot::new(Vec::new())),
            Some(&atomcode_capabilities::session::PresentationFile::default()),
            &meta,
        )?;
    }
    let _ = event_tx.send(ChatEvent::SessionAssigned {
        session_id: session_id.to_string(),
    });
    Ok(())
}

/// Build system prompt for daemon/API mode.
///
/// Aligned with TUI's `AgentLoop::build_system_prompt` to provide the same
/// capabilities (model identity, layered instructions, memory, git snapshot,
/// full rules). The only omission is plan mode (not applicable in API mode).
///
/// This function is self-contained — it does NOT touch any TUI code path.

/// Request to stop a chat session
#[derive(Debug, Deserialize)]
struct StopChatRequest {
    session_id: String,
}

/// Response for stop chat request
#[derive(Debug, Serialize)]
struct StopChatResponse {
    success: bool,
    message: String,
}

/// POST /chat/stop - Stop a running chat session
async fn stop_chat(
    State(state): State<AppState>,
    axum::Extension(client_mode): axum::Extension<SessionMode>,
    Json(req): Json<StopChatRequest>,
) -> impl IntoResponse {
    let session_uuid = uuid::Uuid::parse_str(&req.session_id).ok();
    let state_clone = state.clone();
    daemon_scope(&state, session_uuid, client_mode, || async move {
        // The legacy payload field is named `session_id`, but WebUI sends its
        // first-turn request id here. The registry intentionally resolves both.
        if state_clone.active_chats.stop_alias(&req.session_id).await
            || state_clone.compactions.stop(&req.session_id)
        {
            state_clone.telemetry.track(Event::UseCommand {
                type_: "stop".into(),
                success: Some(true),
                error_kind: None,
                error_data: None,
            });
            (
                axum::http::StatusCode::OK,
                Json(StopChatResponse {
                    success: true,
                    message: t(Msg::WebChatSessionStopped {
                        session_id: &req.session_id.to_string(),
                    })
                    .into_owned(),
                }),
            )
        } else {
            state_clone.telemetry.track(Event::UseCommand {
                type_: "stop".into(),
                success: Some(true),
                error_kind: None,
                error_data: None,
            });
            (
                axum::http::StatusCode::OK,
                Json(StopChatResponse {
                    success: true,
                    message: t(Msg::WebChatSessionNotRunning {
                        session_id: &req.session_id.to_string(),
                    })
                    .into_owned(),
                }),
            )
        }
    })
    .await
}

/// GET /chat/active - Return list of session IDs currently generating
async fn active_chat_sessions(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.active_chats.active_session_ids().await)
}

/// POST /chat/permission - Deliver a permission decision for a pending tool-approval request.
///
/// The browser receives a `permission_request` SSE event (emitted by `/chat`)
/// that contains session_id, call_id and a fresh approval_id. Every choice must
/// echo all three; missing, stale or duplicate identities fail closed.
#[derive(Debug, serde::Deserialize)]
pub struct PermissionDecisionRequest {
    pub session_id: String,
    /// "allow" | "deny" | "always_allow" | "allow_persist"
    pub decision: String,
    pub command: Option<String>,
    /// Full MCP tool name (`mcp__{server}__{tool}`). Accepted for compatibility and
    /// ignored here: `allow_persist` applies to the tool the pending request names,
    /// which the runtime that asked already knows.
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub call_id: Option<String>,
    /// Echo the current permission_request approval_id. Missing/expired IDs fail closed.
    #[serde(default)]
    pub approval_id: Option<String>,
}

async fn chat_permission(
    State(state): State<AppState>,
    Json(req): Json<PermissionDecisionRequest>,
) -> impl IntoResponse {
    use atomcode_capabilities::tools::{parse_permission_decision, PermissionDecision};
    if req.decision == "allow_persist" {
        // The runtime waiting on this answer carries it out, through its own
        // registry and for the tool its request names (`run_chat_turn_v2`).
        let ok = state.pending_permissions.deliver(
            &req.session_id,
            permission_bridge::ChatPermission {
                decision: PermissionDecision::AllowOnce,
                persist_mcp_tool: true,
                persist_project_rule: false,
                edited_command: None,
                call_id: req.call_id,
                approval_id: req.approval_id,
            },
        );
        return Json(serde_json::json!({ "success": ok }));
    }
    if req.decision == "allow_project" {
        let ok = req.call_id.as_deref().is_some_and(|call| {
            state.pending_permissions.deliver_project(
                &req.session_id,
                call,
                req.approval_id.as_deref(),
            )
        });
        return Json(serde_json::json!({"success": ok}));
    }
    let decision = parse_permission_decision(&req.decision);
    let answer = permission_bridge::ChatPermission {
        edited_command: req.command.filter(|_| req.decision == "edit_command"),
        call_id: req.call_id,
        approval_id: req.approval_id,
        ..decision.into()
    };
    if state.pending_permissions.deliver(&req.session_id, answer) {
        Json(serde_json::json!({ "success": true }))
    } else {
        Json(
            serde_json::json!({ "success": false, "error": t(Msg::WebMatchingPendingApprovalEchoCurrentCall) }),
        )
    }
}

#[derive(Debug, serde::Deserialize)]
struct ChatUserInputAnswerRequest {
    session_id: String,
    #[serde(flatten)]
    answer: live_api::UserInputAnswerReq,
}

/// POST /chat/user-input — answer a structured question emitted on the `/chat` SSE stream.
async fn chat_user_input(
    State(state): State<AppState>,
    Json(req): Json<ChatUserInputAnswerRequest>,
) -> impl IntoResponse {
    let request_id = req.answer.request_id;
    let value = req.answer.into_response_value();
    let accepted = state
        .pending_user_inputs
        .deliver(&req.session_id, request_id, value);
    Json(serde_json::json!({ "accepted": accepted }))
}

// --- MCP API handlers ---

#[derive(Serialize)]
struct McpServerStatus {
    name: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize)]
struct McpStatusResponse {
    /// The project whose configuration and trust were read. A path that cannot
    /// round-trip through JSON must not be used as an authorization target.
    #[serde(skip_serializing_if = "Option::is_none")]
    working_dir: Option<String>,
    writable: bool,
    transports: HashMap<String, &'static str>,
    user_servers: Vec<String>,
    /// Who answered: `"live"` — the live session's runtime in this project, whose
    /// `tool_count` is the tools its model is offered right now (a connected
    /// server showing 0 has not had its tools published yet) — or `"daemon"`
    /// when no live session runs here, and every configured server is listed
    /// `disconnected` because nothing is connected.
    source: &'static str,
    servers: Vec<McpServerStatus>,
    /// Whether the current project's `.mcp.json` has been explicitly trusted by
    /// the user.  False means project-source servers are withheld.
    trusted: bool,
    /// Names of project-source MCP servers that are blocked because the project
    /// is not yet trusted.  Empty when trusted or when no project-source servers
    /// are configured.
    blocked: Vec<String>,
}

/// Merge a registry's known server statuses with the full set of *configured*
/// server names. A configured server the registry hasn't recorded yet (still
/// mid-`initialize()` — common for remote HTTP during the connect window) is
/// surfaced as `Connecting`, so the panel shows it immediately instead of an
/// empty list. A status the registry already knows (Connected / Failed /
/// Disconnected) always wins over the synthetic `Connecting`.
fn merge_configured_mcp_statuses(
    statuses: Vec<(String, atomcode_capabilities::mcp::ServerStatus)>,
    configured_names: &[String],
) -> Vec<(String, atomcode_capabilities::mcp::ServerStatus)> {
    let mut by_name: std::collections::BTreeMap<String, atomcode_capabilities::mcp::ServerStatus> =
        statuses.into_iter().collect();
    for name in configured_names {
        by_name
            .entry(name.clone())
            .or_insert(atomcode_capabilities::mcp::ServerStatus::Connecting);
    }
    by_name.into_iter().collect()
}

async fn mcp_status(State(state): State<AppState>) -> Json<McpStatusResponse> {
    let working_dir = state.project.read().await.working_dir.clone();
    let mut all_cfgs = atomcode_capabilities::mcp::load_mcp_config_including_disabled(
        &working_dir,
        atomcode_coding::config::product_dirs_from_env().user(),
    )
    .unwrap_or_default();

    let transports = all_cfgs
        .iter()
        .map(|c| (c.name.clone(), c.config.kind().as_str()))
        .collect();
    let disabled: Vec<_> = all_cfgs
        .iter()
        .filter(|c| c.disabled && c.source == atomcode_capabilities::mcp::McpConfigSource::User)
        .map(|c| c.name.clone())
        .collect();
    all_cfgs.retain(|c| !c.disabled);

    // Trust / blocked enrichment: compute blocked FIRST so we can exclude them from the
    // server rows. Blocked (untrusted-project) servers are withheld — they never
    // connect — so they appear in `blocked[]` only, never also as a row (a
    // contradiction the webui rendered).
    let trusted = atomcode_capabilities::mcp::trust::is_project_trusted(
        &working_dir,
        atomcode_coding::config::product_dirs_from_env().user(),
    );
    let blocked: Vec<String> = atomcode_capabilities::mcp::trust::partition_by_trust(
        all_cfgs.clone(),
        &working_dir,
        atomcode_coding::config::product_dirs_from_env().user(),
    )
    .blocked
    .into_iter()
    .map(|c| c.name)
    .collect();
    let user_servers = all_cfgs
        .iter()
        .filter(|c| matches!(c.source, atomcode_capabilities::mcp::McpConfigSource::User))
        .map(|c| c.name.clone())
        .chain(disabled.iter().cloned())
        .collect();
    let configured_names: Vec<String> = all_cfgs
        .iter()
        .map(|c| c.name.clone())
        .filter(|n| !blocked.contains(n))
        .collect();

    // The only MCP connections are a runtime's own. A live session in this
    // project answers from its registry — the one its model's tools come from —
    // and each server's count is the tools the model is offered right now, so a
    // connected server showing 0 is one whose tools are not in front of the model
    // yet (a switch or reload reconnects). A configured server the registry has
    // not reported yet shows as `connecting`, so a slow handshake reads as one.
    let live = match crate::native_live::mcp_servers().await {
        Ok((live_dir, servers)) if live_dir == working_dir => Some(servers),
        _ => None,
    };
    let (source, statuses, counts) = match live {
        Some(servers) => {
            let counts: HashMap<String, usize> = servers
                .iter()
                .map(|server| (server.name.clone(), server.published_tools))
                .collect();
            let statuses = servers
                .into_iter()
                .map(|server| (server.name, server.status))
                .collect();
            let statuses = merge_configured_mcp_statuses(statuses, &configured_names);
            ("live", statuses, counts)
        }
        // No live session here: nothing is connected — a `/chat` turn starts its
        // own runtime and connects for the length of the turn. The configured
        // servers are listed as such, rather than connecting every one of them a
        // second time only to report on them (and not as `connecting`, which a
        // front end polls on).
        None => {
            let statuses = configured_names
                .into_iter()
                .map(|name| (name, atomcode_capabilities::mcp::ServerStatus::Disconnected))
                .collect();
            ("daemon", statuses, HashMap::new())
        }
    };

    let mut servers =
        build_mcp_server_rows(statuses, |name| counts.get(name).copied().unwrap_or(0));
    servers.retain(|s| !disabled.contains(&s.name));
    servers.extend(disabled.into_iter().map(|name| McpServerStatus {
        name,
        status: "disabled".into(),
        tool_count: None,
        error: None,
    }));
    Json(McpStatusResponse {
        working_dir: working_dir.to_str().map(str::to_owned),
        writable: state.enforce_token,
        transports,
        user_servers,
        source,
        servers,
        trusted,
        blocked,
    })
}

/// Build the `/mcp` status server rows from raw registry statuses.
///
/// Blocked (untrusted-project) servers are surfaced ONLY via the response's
/// `blocked[]` list — never as a server row. The capabilities `McpRegistry`
/// reports withheld servers as `ServerStatus::BlockedUntrusted` (core's enum had
/// no such variant), so without this skip they would render twice: once as a
/// "blocked" status row here and once in the blocked banner.
fn build_mcp_server_rows(
    statuses: Vec<(String, atomcode_capabilities::mcp::ServerStatus)>,
    tool_count: impl Fn(&str) -> usize,
) -> Vec<McpServerStatus> {
    use atomcode_capabilities::mcp::ServerStatus;
    let mut servers = Vec::new();
    for (name, status) in statuses {
        let (status_str, error) = match &status {
            ServerStatus::Connecting => ("connecting".to_string(), None),
            ServerStatus::Connected => ("connected".to_string(), None),
            ServerStatus::Failed(e) => ("error".to_string(), Some(e.clone())),
            ServerStatus::Disconnected => ("disconnected".to_string(), None),
            // Withheld: represented in `blocked[]` only, never as a server row.
            ServerStatus::BlockedUntrusted => continue,
        };
        let tool_count = if matches!(status, ServerStatus::Connected) {
            Some(tool_count(&name))
        } else {
            None
        };
        servers.push(McpServerStatus {
            name,
            status: status_str,
            tool_count,
            error,
        });
    }
    servers
}

/// Reconnect the live session's MCP servers and wait for their tools. With no
/// live session nothing is connected, so there is nothing to reload: the next
/// runtime reads the config fresh when it starts.
async fn mcp_reload() -> Json<serde_json::Value> {
    let runtime_reloaded = match crate::native_live::binding() {
        Ok(_) => crate::native_live::reload_capabilities().await.is_ok(),
        Err(_) => true,
    };
    Json(serde_json::json!({
        "ok": runtime_reloaded,
        "status": "reloading",
        "runtime_reloaded": runtime_reloaded,
    }))
}

/// Wait for the first shutdown signal (Ctrl-C, SIGTERM on Unix, or watch channel).
/// Once received, log and return so that `axum::serve(...).with_graceful_shutdown(...)`
/// can begin draining in-flight connections. (R10.1, R7.2, R7.3)
async fn shutdown_signal(mut shutdown_rx: watch::Receiver<bool>) {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.ok();
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut s) = signal(SignalKind::terminate()) {
            s.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    let http_shutdown = async {
        // Wait until the watch channel value becomes true (sent by POST /shutdown)
        while !*shutdown_rx.borrow_and_update() {
            if shutdown_rx.changed().await.is_err() {
                // Sender dropped — treat as shutdown
                break;
            }
        }
    };

    tokio::select! {
        _ = ctrl_c => { tracing::info!("Received Ctrl-C, starting graceful shutdown"); }
        _ = terminate => { tracing::info!("Received SIGTERM, starting graceful shutdown"); }
        _ = http_shutdown => { tracing::info!("Received /shutdown request, starting graceful shutdown"); }
    }
}

async fn owner_stopped(mut receiver: watch::Receiver<bool>) {
    while !*receiver.borrow_and_update() {
        if receiver.changed().await.is_err() {
            break;
        }
    }
}

async fn serve_http(
    listener: tokio::net::TcpListener,
    mut app: axum::Router,
    shutdown: watch::Receiver<bool>,
    owner: Option<watch::Sender<bool>>,
) -> std::io::Result<()> {
    if owner.is_some() {
        let receiver = shutdown.clone();
        app = app.layer(axum::middleware::from_fn(
            move |request, next: axum::middleware::Next| {
                let receiver = receiver.clone();
                async move {
                    let response = tokio::select! {
                        biased;
                        _ = owner_stopped(receiver.clone()) => {
                            return axum::response::Response::builder()
                                .status(StatusCode::SERVICE_UNAVAILABLE)
                                .header(header::CONNECTION, "close")
                                .body(axum::body::Body::empty()).unwrap();
                        }
                        response = next.run(request) => response,
                    };
                    let (parts, body) = response.into_parts();
                    let body = body.into_data_stream().take_until(owner_stopped(receiver));
                    axum::response::Response::from_parts(parts, axum::body::Body::from_stream(body))
                }
            },
        ));
    }
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal(shutdown).await;
        // The host, HTTP /shutdown, and OS signals converge on the same fact.
        // Streaming bodies must see it too, otherwise graceful shutdown can
        // wait forever for an old EventSource connection.
        if let Some(owner) = owner {
            owner.send_replace(true);
        }
    })
    .await
}

#[cfg(test)]
mod embedded_http_stop_tests {
    use super::*;

    #[tokio::test]
    async fn restarting_with_a_reused_http_client_accepts_only_the_new_instance_token() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut port = 0;
        let mut previous = None;
        for _ in 0..3 {
            let tokens = auth_token::WebuiTokenStore::new();
            let token = tokens.mint();
            let app = axum::Router::new().route(
                "/",
                axum::routing::get(move |headers: axum::http::HeaderMap| {
                    let tokens = tokens.clone();
                    async move {
                        let supplied = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|h| h.to_str().ok());
                        match auth_token::token_from_header(supplied) {
                            Some(token) if tokens.is_valid(&token) => StatusCode::OK,
                            _ => StatusCode::UNAUTHORIZED,
                        }
                    }
                }),
            );
            let (listener, actual_port) = bind_scanning("127.0.0.1", port, 100).await.unwrap();
            port = actual_port;
            let (stop, receiver) = watch::channel(false);
            let task = tokio::spawn(serve_http(listener, app, receiver, Some(stop.clone())));
            let url = format!("http://127.0.0.1:{port}/");
            let response = client.get(&url).bearer_auth(&token).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            response.bytes().await.unwrap(); // Return the connection to the browser-like pool.
            if let Some(old_token) = previous {
                let response = client
                    .get(&url)
                    .bearer_auth(old_token)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
                response.bytes().await.unwrap();
            }
            stop.send_replace(true);
            task.await.unwrap().unwrap();
            previous = Some(token);
        }
    }

    #[tokio::test]
    async fn stopping_an_embedded_server_closes_pending_streaming_bodies() {
        let stream = futures::stream::once(async {
            Ok::<_, std::convert::Infallible>(axum::body::Bytes::from_static(b"data: started\n\n"))
        })
        .chain(futures::stream::pending());
        let body = Arc::new(std::sync::Mutex::new(Some(axum::body::Body::from_stream(
            stream,
        ))));
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(move || {
                let body = body.clone();
                async move { body.lock().unwrap().take().unwrap() }
            }),
        );
        let (listener, port) = bind_scanning("127.0.0.1", 0, 100).await.unwrap();
        let (stop, receiver) = watch::channel(false);
        let task = tokio::spawn(serve_http(listener, app, receiver, Some(stop.clone())));
        let mut response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.chunk().await.unwrap().unwrap(),
            "data: started\n\n"
        );
        stop.send_replace(true);
        task.await.unwrap().unwrap();
        assert!(!matches!(response.chunk().await, Ok(Some(_))));
    }

    #[tokio::test]
    async fn stopping_before_server_bootstrap_is_not_lost() {
        let (listener, _) = bind_scanning("127.0.0.1", 0, 100).await.unwrap();
        let (stop, _) = watch::channel(false);
        stop.send_replace(true);
        let receiver = stop.subscribe();
        serve_http(listener, axum::Router::new(), receiver, Some(stop.clone()))
            .await
            .unwrap();
    }
}

/// Install a panic hook that emits a scrubbed `Event::Panic` telemetry event
/// before delegating to the default hook (preserving stderr output). (R9.1-R9.4)
fn install_panic_hook(telemetry: Arc<Telemetry>) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let home = atomcode_telemetry::identity::real_home_dir();
        let cwd = std::env::current_dir().ok();
        let loc = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown".into());
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let scrubbed_loc =
            atomcode_telemetry::scrub::scrub_path(&loc, home.as_deref(), cwd.as_deref());
        let scrubbed_msg =
            atomcode_telemetry::scrub::message_head(&msg, home.as_deref(), cwd.as_deref());
        let frames =
            atomcode_telemetry::scrub::backtrace_top_k(&bt, 5, home.as_deref(), cwd.as_deref());
        telemetry.track(Event::Panic {
            location: scrubbed_loc,
            message_head: scrubbed_msg,
            thread: std::thread::current().name().unwrap_or("unknown").into(),
            backtrace_top_5: frames,
            error_kind: Some("panic".to_string()),
            error_data: Some(
                serde_json::json!({
                    "session_duration_secs": telemetry.uptime().as_secs() as u32,
                    "turns_completed": null,
                    "last_tool_name": null,
                    "last_event": null,
                })
                .to_string(),
            ),
        });
        default_hook(info); // R9.4: preserve stderr output
    }));
}

/// Get current unix timestamp in milliseconds.
fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Spawn a background task that checks for idle timeout and triggers shutdown.
fn spawn_idle_timeout_task(
    idle_timeout_secs: u64,
    last_activity: Arc<std::sync::atomic::AtomicI64>,
    active_connections: Arc<std::sync::atomic::AtomicUsize>,
    active_chats: ActiveChatRegistry,
    shutdown_tx: watch::Sender<bool>,
) {
    if idle_timeout_secs == 0 {
        return; // Disabled
    }
    let timeout_ms = (idle_timeout_secs * 1000) as i64;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.tick().await; // consume immediate first tick
        loop {
            interval.tick().await;
            let conns = active_connections.load(std::sync::atomic::Ordering::Relaxed);
            if conns > 0 {
                continue; // Active streaming connections, not idle
            }
            if active_chats.has_active_operations().await {
                continue; // The SSE consumer disconnected, but its chat still runs.
            }
            if native_live::has_unfinished_work().await {
                continue; // So does a live conversation nobody has open: a phone put away.
            }
            let last = last_activity.load(std::sync::atomic::Ordering::Relaxed);
            let elapsed = now_unix_ms() - last;
            if elapsed >= timeout_ms {
                tracing::info!(
                    elapsed_mins = elapsed / 60_000,
                    timeout_mins = idle_timeout_secs / 60,
                    "Daemon idle timeout reached, shutting down"
                );
                shutdown_tx.send(true).ok();
                break;
            }
        }
    });
}

// ============================================================================
// 进程内 webui 启动器（Task 9）
// ============================================================================

/// 进程内 webui server 的全局句柄。在主进程第一次调用
/// [`ensure_server_and_open`] 时初始化；`stop_server` 可清除以支持重启。
struct WebuiHandle {
    /// 与 server 共享的同一 token store；用于 mint 一次性 token。
    tokens: auth_token::WebuiTokenStore,
    /// server 绑定的端口。
    port: u16,
    /// server 绑定的地址（如 `127.0.0.1` / `0.0.0.0`）；换绑前需先 stop。
    host: String,
    /// Task completion monitor; stopping must drain HTTP connections, not abort accept.
    abort: tokio::task::AbortHandle,
    shutdown: watch::Sender<bool>,
    relay_url: Option<String>,
    relay_error: Option<String>,
    relay_starter: Option<WebuiRelayStarter>,
}

static WEBUI: std::sync::Mutex<Option<WebuiHandle>> = std::sync::Mutex::new(None);

/// The port this process's webui is serving on, while it is serving.
///
/// `None` when it never started (the bind failed) or has stopped since — which
/// `atomcode webui` asks so that it exits instead of staying up with nothing
/// listening, the shape that let a launcher script pile up idle processes.
pub fn webui_port() -> Option<u16> {
    let guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .filter(|handle| !handle.abort.is_finished())
        .map(|handle| handle.port)
}

/// Host-owned side effect; credentials remain in memory, outside runtime config.
pub type WebuiRelayStarter = Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync,
>;

pub fn set_webui_relay_starter(target: &WebuiRelayTarget, starter: WebuiRelayStarter) {
    let mut guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(handle) = guard
        .as_mut()
        .filter(|h| h.port == target.port && h.tokens.is_valid(&target.token))
    {
        handle.relay_starter = Some(starter);
    }
}

/// Host-owned tunnel presentation; never used as an authentication bypass.
/// Fired when a chat turn starts, and again when the last one ends.
///
/// The phone needs exactly this: keeping the CPU awake has to follow the
/// runtime's turn lifecycle, because a poller cannot wake an already sleeping
/// device to discover that a turn began. Injected by the host rather than called
/// directly, so this crate stays free of Android/JNI knowledge.
static TURN_HOOK: std::sync::OnceLock<Box<dyn Fn(bool) + Send + Sync>> = std::sync::OnceLock::new();

/// Install the turn-lifecycle hook. Only the first call has an effect.
pub fn set_turn_hook(hook: Box<dyn Fn(bool) + Send + Sync>) {
    let _ = TURN_HOOK.set(hook);
}

/// Install the scheduled-task alarm hook (`Option<i64>`: the next due instant in
/// unix seconds, or `None` when nothing is scheduled). Same shape and reason as
/// [`set_turn_hook`]: the platform needs a fact only the runtime knows, and this
/// crate stays free of Android/JNI knowledge.
#[cfg(target_os = "android")]
pub use schedule_runner::set_wake_hook;

pub(crate) fn fire_turn(active: bool) {
    if let Some(hook) = TURN_HOOK.get() {
        hook(active);
    }
}

// Reopening /webui mints a new owner token and can change the page query
// while the same tunnel is still running. Only the origin and route identify it.
fn webui_relay_identity(link: &str) -> Option<(String, String)> {
    let url = reqwest::Url::parse(link).ok()?;
    let mut route = url.clone();
    route.set_query(Some(url.fragment()?));
    let (_, value) = route.query_pairs().find(|(key, _)| key == "relay")?;
    if value.is_empty() {
        return None;
    }
    Some((url.origin().ascii_serialization(), value.into_owned()))
}

pub fn set_webui_relay_access(
    target: &WebuiRelayTarget,
    url: Option<String>,
    error: Option<String>,
) {
    let mut guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(handle) = guard
        .as_mut()
        .filter(|h| h.port == target.port && h.tokens.is_valid(&target.token))
    {
        if let Some(previous) = handle.relay_url.as_deref() {
            let next = url.as_deref().and_then(webui_relay_identity);
            if next.is_none() || next != webui_relay_identity(previous) {
                handle.tokens.devices.lock().unwrap().clear();
            }
        }
        handle.relay_url = url;
        handle.relay_error = error;
    }
}

/// Say that starting it again failed while the tunnel that was running still is:
/// the link and the devices paired over it stay.
pub fn set_webui_relay_error(target: &WebuiRelayTarget, error: String) {
    let mut guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(handle) = guard
        .as_mut()
        .filter(|h| h.port == target.port && h.tokens.is_valid(&target.token))
    {
        handle.relay_error = Some(error);
    }
}

/// Clear presentation when the host has retired its tunnel.
pub fn clear_webui_relay_access() {
    let mut guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(handle) = guard.as_mut() {
        handle.tokens.devices.lock().unwrap().clear();
        handle.relay_url = None;
        handle.relay_error = None;
    }
}

fn port_unavailable(error: &std::io::Error, windows: bool) -> bool {
    error.kind() == std::io::ErrorKind::AddrInUse
        || (windows && matches!(error.raw_os_error(), Some(10013 | 10048)))
}

fn bind_failure_hint(error: &anyhow::Error, windows: bool) -> String {
    if !error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| port_unavailable(error, windows))
    {
        return String::new();
    }
    let hint = t(if windows {
        Msg::WebuiPortHintWindows
    } else {
        Msg::WebuiPortHint
    });
    format!("\n{hint}")
}

/// 从 `start_port` 起尝试绑定 `host`，遇端口不可用则递增，直到成功或试满
/// `max_tries` 个端口。返回已绑定的监听器与其真实端口（取自 `local_addr`，
/// 故 `start_port == 0` 时也会回填 OS 分配的端口）。其他绑定错误立即返回。
async fn bind_scanning(
    host: &str,
    start_port: u16,
    max_tries: u16,
) -> anyhow::Result<(tokio::net::TcpListener, u16)> {
    bind_scanning_with(host, start_port, max_tries, cfg!(windows), false, |addr| {
        tokio::net::TcpListener::bind(addr)
    })
    .await
}

async fn bind_scanning_with<B, F>(
    host: &str,
    start_port: u16,
    max_tries: u16,
    windows: bool,
    dynamic_fallback: bool,
    mut bind: B,
) -> anyhow::Result<(tokio::net::TcpListener, u16)>
where
    B: FnMut(String) -> F,
    F: std::future::Future<Output = std::io::Result<tokio::net::TcpListener>>,
{
    let mut last_err: Option<std::io::Error> = None;
    for offset in 0..max_tries {
        let Some(port) = start_port.checked_add(offset) else {
            break; // 触及 u16 上限
        };
        let addr = webui_authority(host, port);
        match bind(addr).await {
            Ok(listener) => {
                let actual = listener.local_addr()?.port();
                return Ok((listener, actual));
            }
            Err(e) if port_unavailable(&e, windows) => {
                last_err = Some(e);
                continue;
            }
            // 其他权限、地址等错误不当作端口不可用，立即返回。
            Err(e) => return Err(e.into()),
        }
    }
    let try_dynamic = windows && dynamic_fallback && start_port != 0 && last_err.is_some();
    let scan_error = last_err
        .map(anyhow::Error::from)
        .unwrap_or_else(|| anyhow::anyhow!(t(Msg::WebNoPortsAttempted)))
        .context(
            t(Msg::WebNoFreePortAfterMostAttempts {
                max_tries: &max_tries.to_string(),
                host: &host.to_string(),
                start_port: &start_port.to_string(),
            })
            .into_owned(),
        );
    if try_dynamic {
        let listener = bind(webui_authority(host, 0)).await.map_err(|error| {
            scan_error.context(
                t(Msg::WebFailedBindSystemAssignedPort {
                    error: &error.to_string(),
                })
                .into_owned(),
            )
        })?;
        let actual = listener.local_addr()?.port();
        return Ok((listener, actual));
    }
    Err(scan_error)
}

/// 探测本机主用的非回环 IPv4（用 UDP connect 选路，不实际发包）。绑定非回环地址
/// 时用于给出可供其它设备访问的 URL 提示；拿不到则返回 None。
fn primary_lan_ipv4() -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    // connect 仅让内核按路由表选定出口网卡，不会真的发包。
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => {
            Some(v4.to_string())
        }
        _ => None,
    }
}

/// 进程内 webui server 的默认端口。**刻意区别于 IDE 守护进程的 13456**。
///
/// 进程内 webui（TUI `/webui`、`atomcode webui`）与 IDE（VSCode/JetBrains）自带的
/// 守护进程**都默认 `enforce_token=true`**，各自把本地 token 写到按端口命名的
/// `daemon-<port>.json`。二者若共用 13456，既会争抢同一个 socket，又会让两侧写入
/// 同一个 token 文件、相互覆盖：后起的实例要么 bind 失败，要么让客户端携带到另一个
/// 实例的 token，于是 `/project`、`/models`、`/chat` 乃至 `/shutdown` 都因 token 不匹配
/// 返回 401，扩展既用不了也停不掉它，表现为“daemon started but not responding”。
/// 让 webui 默认错开到 13457，端口与 token 文件一起分离，即可彻底避免
/// （webui 的访问 URL 是生成的，端口号对用户无感；被占时仍会向上扫描）。
pub const WEBUI_DEFAULT_PORT: u16 = atomcode_config::distribution::WEBUI_PORT;

fn webui_authority(host: &str, port: u16) -> String {
    if host.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Default and command-line launches retain the historical port scan. A port
/// saved in config is a stable address for bookmarks and reverse proxies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebuiPort {
    Default,
    Preferred(u16),
    Fixed(u16),
    /// Explicit reopen reuses any live binding. Only a cold start enforces this port.
    ReuseOrFixed(u16),
}

impl WebuiPort {
    pub fn requested(self) -> Option<u16> {
        match self {
            Self::Default => None,
            Self::Preferred(port) | Self::Fixed(port) | Self::ReuseOrFixed(port) => Some(port),
        }
    }

    fn scan_limit(self) -> u16 {
        match self {
            Self::Fixed(_) | Self::ReuseOrFixed(_) | Self::Preferred(0) => 1,
            _ => 100,
        }
    }
}

/// Launch feedback for a frontend. URLs contain credentials; do not log them.
pub struct WebuiLaunch {
    pub message: String,
    /// Usable phone URL. The local launcher requires a non-loopback address;
    /// the host may replace it with an authenticated relay URL.
    pub qr_url: Option<String>,
    /// Authenticated local endpoint for a host-owned relay. Never log credentials.
    pub relay_target: Option<WebuiRelayTarget>,
}

#[derive(Clone)]
pub struct WebuiRelayTarget {
    pub port: u16,
    pub endpoint: String,
    pub token: String,
}

/// 确保进程内 webui server 已起（已停止则重启），mint 一次性 token；`open_browser`
/// 为 `true` 时自动打开浏览器，`false` 时跳过（脚本/桌面客户端集成场景），URL 仍随状态串返回。
///
/// 返回给用户展示的状态串。在 `atomcode` 主程序（已有 tokio runtime）内调用。
/// `host` 为绑定地址（默认 `127.0.0.1`；`0.0.0.0` 暴露到局域网/外网）。
/// `port` 为首选端口，被占用时自动向上扫描。
///
/// 不再轮询等待绑定：先在本函数内同步绑定端口（亚毫秒级，且借此拿到真实端口、
/// 支持动态端口），再把已绑定的 listener 交给后台 `run_server`。浏览器随即打开，
/// 页面靠 SPA 自带 loading 态在 server bootstrap 完成前过渡。
pub async fn ensure_server_and_open(
    host: &str,
    port: u16,
    sync: bool,
    open_browser: bool,
) -> String {
    launch_webui(host, Some(port), sync, open_browser)
        .await
        .message
}

/// Start/reuse the embedded server and return its actual access URL separately
/// from presentation text, so frontends never need to parse a translated report.
pub async fn launch_webui(
    host: &str,
    requested_port: Option<u16>,
    sync: bool,
    open_browser: bool,
) -> WebuiLaunch {
    let port = requested_port.map_or(WebuiPort::Default, WebuiPort::Preferred);
    launch_webui_with_port(host, port, sync, open_browser).await
}

/// Which browser launcher `/webui` uses. On HarmonyOS both paths reach the device
/// browser via `aa`; `open_local_url` keeps the `aa` wait on `spawn_blocking`
/// (plus the `ATOMCODE_OPEN_COMMAND` override) rather than blocking a runtime thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WebuiBrowserLauncher {
    LocalUrl,
    AuthOpenBrowser,
}

fn webui_browser_launcher(ohos: bool) -> WebuiBrowserLauncher {
    if ohos {
        WebuiBrowserLauncher::LocalUrl
    } else {
        WebuiBrowserLauncher::AuthOpenBrowser
    }
}

async fn open_webui_browser(url: &str) -> bool {
    dispatch_webui_browser(
        webui_browser_launcher(cfg!(target_env = "ohos")),
        url.to_string(),
        |u| async move {
            match atomcode_capabilities::tools::open_local_url(&u).await {
                Ok(_) => true,
                Err(_) => {
                    // The opener includes the full one-time URL in its manual fallback.
                    tracing::warn!(target: "atomcode::webui", "webui browser auto-open failed");
                    false
                }
            }
        },
        |u| atomcode_auth::oauth::open_browser(&u).is_ok(),
    )
    .await
}

/// Run the branch selected by `launcher` through the two given opener calls, so
/// tests can observe which one actually runs without spawning a real browser.
async fn dispatch_webui_browser<F, Fut>(
    launcher: WebuiBrowserLauncher,
    url: String,
    open_local: F,
    open_auth: impl FnOnce(String) -> bool,
) -> bool
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    match launcher {
        WebuiBrowserLauncher::LocalUrl => open_local(url).await,
        WebuiBrowserLauncher::AuthOpenBrowser => open_auth(url),
    }
}

/// Launch with an explicit binding policy, including fixed ports from config.
pub async fn launch_webui_with_port(
    host: &str,
    requested_port: WebuiPort,
    sync: bool,
    open_browser: bool,
) -> WebuiLaunch {
    launch_webui_page(
        host,
        requested_port,
        WebuiPage::new(sync, None),
        open_browser,
    )
    .await
}

/// Per-link display options, independent of the reusable server and its credentials.
#[derive(Clone, Copy)]
pub struct WebuiPage {
    sync: bool,
    festive: Option<&'static str>,
}

impl WebuiPage {
    pub fn new(sync: bool, festive: Option<&str>) -> Self {
        Self {
            sync,
            festive: match festive {
                Some("newyear") => Some("newyear"),
                Some("spring") => Some("spring"),
                _ => None,
            },
        }
    }

    /// Append to a local token query or start a relay query before its fragment.
    pub fn query_suffix(self, separator: char) -> String {
        let mut suffix = String::new();
        if self.sync {
            suffix.push(separator);
            suffix.push_str("sync=1");
        }
        if let Some(name) = self.festive {
            suffix.push(if self.sync { '&' } else { separator });
            suffix.push_str("festive=");
            suffix.push_str(name);
        }
        suffix
    }
}

pub async fn launch_webui_page(
    host: &str,
    requested_port: WebuiPort,
    page: WebuiPage,
    open_browser: bool,
) -> WebuiLaunch {
    let port = requested_port.requested().unwrap_or(WEBUI_DEFAULT_PORT);
    // 1) 短临界区判定能否复用仍在运行的 server（std Mutex guard 不可跨 .await）。
    //    复用时连同其绑定地址一起取出：换绑需先 /webui stop。
    let reuse = {
        let guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(handle) if !handle.abort.is_finished() => {
                Some((handle.tokens.clone(), handle.port, handle.host.clone()))
            }
            _ => None,
        }
    };

    let (tokens, actual_port, bound_host) = if let Some((tokens, p, h)) = reuse {
        if matches!(requested_port, WebuiPort::Fixed(port) if port != 0 && (port != p || host != h))
        {
            return WebuiLaunch {
                message: t(Msg::WebuiAlreadyAt {
                    running: &format!("{h}:{p}"),
                    wanted: &format!("{host}:{port}"),
                })
                .into_owned(),
                qr_url: None,
                relay_target: None,
            };
        }
        (tokens, p, h)
    } else {
        // 2) 预绑定端口：首选 `port`，被占则递增扫描（拿到真实端口）。按请求的 host 绑定。
        let (listener, actual_port) = match bind_scanning_with(
            host,
            port,
            requested_port.scan_limit(),
            cfg!(windows),
            requested_port == WebuiPort::Default,
            |addr| tokio::net::TcpListener::bind(addr),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                // Into the log as well as the answer: `atomcode webui` run from a
                // script prints the answer where nobody reads it, and a failed
                // start used to leave nothing in `atomcode.log` at all.
                tracing::error!(target: "atomcode::webui", %host, port, error = %format!("{e:#}"), "webui failed to bind");
                return WebuiLaunch {
                    message: format!(
                        "{}{}",
                        t(Msg::WebuiBindFailed {
                            addr: &format!("{host}:{port}"),
                            error: &format!("{e:#}"),
                        }),
                        bind_failure_hint(&e, cfg!(windows))
                    ),
                    qr_url: None,
                    relay_target: None,
                };
            }
        };
        if port != 0 && actual_port != port {
            // An installed app (PWA) is tied to the port it was installed from;
            // on another one it finds nothing. Said where it can be found later.
            tracing::warn!(target: "atomcode::webui", requested = port, actual = actual_port, "webui port was unavailable; bound a different port");
        }
        tracing::info!(target: "atomcode::webui", %host, port = actual_port, "webui listening");
        let tokens = auth_token::WebuiTokenStore::new();
        let (shutdown, _) = watch::channel(false);
        let opts = ServerOpts {
            host: host.to_string(),
            port: actual_port,
            // 与 parse_daemon_args 的“无 --no-telemetry”默认一致。
            cli_override: CliOverride::default(),
            // 0 = 关闭 idle 看门狗（见 spawn_idle_timeout_task：idle_timeout_secs==0 直接 return）。
            // 进程内 webui 应随主程序常驻，不能自行 idle 关停。
            idle_timeout_secs: 0,
            // 进程内 webui（TUI `/webui`、`atomcode webui`）的会话开启事件应归因到 webui，
            // 而非 parse_daemon_args 的默认 Ide。run_server 启动时据此发 OpenAtomcode{mode:webui}，
            // 让"webui 会话开启数"可被统计——逐请求的 X-AtomCode-Client 头只覆盖会话内事件，
            // 覆盖不到会话级的 open。宿主进程（TUI/CLI）自身的 OpenAtomcode 早已单独上报，互不影响。
            startup_mode: SessionMode::Webui,
            // 传入同一 store：server 进入 webui 模式（enforce_token=true）并用它校验 token。
            webui_tokens: Some(tokens.clone()),
            // 进程内启动：抑制启动横幅，避免污染 TUI 画面。
            quiet: true,
            // `atomcode webui` 的初始目录应是用户运行命令的目录，而非 config 默认。
            working_dir_override: std::env::current_dir().ok(),
            // 预绑定的监听器：run_server 直接复用，跳过内部 bind。
            prebound_listener: Some(listener),
            owner_shutdown: Some(shutdown.clone()),
            // webui 模式不需要 app user_id 校验。
            app_user_id: None,
            // 进程内 webui 不写 token 文件（token 通过 WebuiTokenStore 共享）。
            daemon_token_file: None,
        };
        let task = tokio::spawn(async move {
            if let Err(e) = run_server(opts).await {
                tracing::error!(target: "atomcode::webui", error = %e, "webui server stopped with an error");
                eprintln!(
                    "{}",
                    t(Msg::WebWebuiServerError {
                        error: &e.to_string()
                    })
                );
            }
        });
        {
            let mut guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(WebuiHandle {
                tokens: tokens.clone(),
                port: actual_port,
                host: host.to_string(),
                abort: task.abort_handle(),
                shutdown,
                relay_url: None,
                relay_error: None,
                relay_starter: None,
            });
        }
        (tokens, actual_port, host.to_string())
    };

    let token = tokens.mint();
    // 选择自动打开浏览器用的本机地址：
    // - 回环（127.0.0.1/localhost/::1）或通配（0.0.0.0/::）绑定时，回环都在监听集合内，用 127.0.0.1；
    // - 绑定到具体非回环地址（如 Tailscale 100.x）时，socket 只监听那一个地址，127.0.0.1 不在
    //   监听集合内，用它打开会 ERR_CONNECTION_REFUSED。此时必须用真实绑定地址打开。
    let page_suffix = page.query_suffix('&');
    let is_wildcard = bound_host == "0.0.0.0" || bound_host == "::";
    // 通配绑定（用户意在暴露到网络）时探测本机局域网 IP。
    let lan_ip = if is_wildcard {
        primary_lan_ipv4()
    } else {
        None
    };
    // 选择自动打开浏览器 + 主显示用的地址：
    // - 回环绑定：保留绑定地址，IPv6 回环不应被替换成 IPv4。
    // - 通配绑定（0.0.0.0/::）：优先用局域网 IP —— 它在本机和其它设备上都可访问，
    //   契合 `--host 0.0.0.0` 暴露到网络的意图；用 127.0.0.1 只在本机有效、对远端
    //   设备（手机/另一台机器）打开就是连接被拒。探测不到局域网 IP 时才回退 127.0.0.1。
    // - 绑定具体非回环地址（如 Tailscale 100.x）：socket 只监听该地址，必须用它。
    let open_host: String = if let Some(ip) = lan_ip {
        ip
    } else if is_wildcard {
        "127.0.0.1".to_string()
    } else {
        bound_host.clone()
    };
    let endpoint = format!("http://{}", webui_authority(&open_host, actual_port));
    let local_url = format!("{endpoint}/?token={token}{page_suffix}");
    let browser_opened = open_browser && open_webui_browser(&local_url).await;
    let mut msg = t(if !open_browser {
        Msg::WebuiStartedNoBrowser { url: &local_url }
    } else if browser_opened {
        Msg::WebuiOpenedInBrowser { url: &local_url }
    } else {
        Msg::WebuiOpenByHand { url: &local_url }
    })
    .into_owned();
    let mut note = |note: Msg<'_>| {
        msg.push('\n');
        msg.push_str(&t(note));
    };

    // 复用了一个绑定地址不同的运行实例：提示如何换绑。
    if bound_host.as_str() != host {
        note(Msg::WebuiBoundElsewhere {
            bound: &bound_host,
            wanted: host,
        });
    }

    // 绑定了非回环地址：给出访问 URL + 安全/作用域提示。
    if !is_loopback_authority(&bound_host) {
        if is_wildcard {
            // The LAN address is primary; retain loopback as a local fallback.
            note(Msg::WebuiLocalFallback {
                url: &format!("http://127.0.0.1:{actual_port}/?token={token}{page_suffix}"),
            });
            note(Msg::WebuiLanWarning);
        } else {
            // 显式指定了具体地址：local_url 已是该地址，这里仅补安全提示。
            note(Msg::WebuiExposedWarning);
        }
    }

    WebuiLaunch {
        message: msg,
        qr_url: webui_qr_url(&open_host, local_url),
        relay_target: Some(WebuiRelayTarget {
            port: actual_port,
            endpoint,
            token,
        }),
    }
}

fn webui_qr_url(host: &str, url: String) -> Option<String> {
    (!is_loopback_authority(host) && host != "0.0.0.0" && host != "::").then_some(url)
}

#[cfg(test)]
mod webui_qr_tests {
    use super::*;

    #[test]
    fn festive_preview_survives_token_handoff_with_or_without_sync() {
        for (sync, name, expected) in [
            (true, Some("newyear"), "sync=1&festive=newyear"),
            (false, Some("spring"), "festive=spring"),
            (true, None, "sync=1"),
            (false, Some("spring&sync=1"), ""),
        ] {
            let suffix = WebuiPage::new(sync, name).query_suffix('&');
            assert_eq!(
                strip_query_key(&format!("token=abc{suffix}"), "token"),
                expected
            );
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn configured_webui_port_reports_conflict_without_trying_another_port() {
        for (windows, error) in [(false, None), (true, Some(10013)), (true, Some(10048))] {
            let port = WebuiPort::Fixed(20000);
            let mut attempted = Vec::new();
            let result = bind_scanning_with(
                "127.0.0.1",
                20000,
                port.scan_limit(),
                windows,
                false,
                |addr| {
                    attempted.push(addr);
                    std::future::ready(Err(match error {
                        Some(code) => std::io::Error::from_raw_os_error(code),
                        None => std::io::Error::from(std::io::ErrorKind::AddrInUse),
                    }))
                },
            )
            .await;
            assert_eq!(attempted, ["127.0.0.1:20000"]);
            assert!(bind_failure_hint(&result.unwrap_err(), windows).contains("--port 0"));
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn webui_reopen_reuses_the_actual_port_without_relaxing_fixed_startup() {
        let host = "127.0.0.1";
        let first = launch_webui_with_port(host, WebuiPort::Preferred(0), false, false)
            .await
            .relay_target
            .unwrap();
        let configured = if first.port == 20000 { 20001 } else { 20000 };
        let fixed = launch_webui_with_port(host, WebuiPort::Fixed(configured), false, false).await;
        assert!(fixed.relay_target.is_none());
        let reopen = WebuiPort::ReuseOrFixed(configured);
        assert_eq!(reopen.requested(), Some(configured));
        assert_eq!(reopen.scan_limit(), 1);
        let second = launch_webui_with_port(host, reopen, true, false)
            .await
            .relay_target
            .unwrap();
        stop_server();
        assert_eq!(first.endpoint, second.endpoint);
        assert!(first.token != second.token);
    }

    #[tokio::test]
    async fn configured_webui_zero_requests_a_system_port() {
        let mode = WebuiPort::Fixed(0);
        let (_listener, actual_port) =
            bind_scanning("127.0.0.1", mode.requested().unwrap(), mode.scan_limit())
                .await
                .unwrap();
        assert_ne!(actual_port, 0);
        assert_eq!(
            webui_authority("::1", actual_port),
            format!("[::1]:{actual_port}")
        );
    }

    #[test]
    fn mobile_qr_requires_an_actual_non_loopback_access_address() {
        for host in ["127.0.0.1", "localhost", "::1", "0.0.0.0", "::"] {
            assert!(webui_qr_url(host, "unused".into()).is_none(), "{host}");
        }
        let url = "http://192.168.1.9:20001/?token=test-token&sync=1";
        assert_eq!(
            webui_qr_url("192.168.1.9", url.into()).as_deref(),
            Some(url)
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn harmonyos_webui_browser_open_uses_local_url_opener_not_auth_xdg_open() {
        use std::sync::{Arc, Mutex};
        let url = "http://127.0.0.1:20001/?token=t";
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));

        let local_calls = calls.clone();
        let auth_calls = calls.clone();
        let opened_via_local = dispatch_webui_browser(
            webui_browser_launcher(true),
            url.to_string(),
            move |u| {
                local_calls.lock().unwrap().push(format!("local:{u}"));
                std::future::ready(true)
            },
            move |u| {
                auth_calls.lock().unwrap().push(format!("auth:{u}"));
                false
            },
        )
        .await;
        assert!(opened_via_local);
        assert_eq!(calls.lock().unwrap().as_slice(), [format!("local:{url}")]);

        calls.lock().unwrap().clear();
        let local_calls = calls.clone();
        let auth_calls = calls.clone();
        let opened_via_auth = dispatch_webui_browser(
            webui_browser_launcher(false),
            url.to_string(),
            move |u| {
                local_calls.lock().unwrap().push(format!("local:{u}"));
                std::future::ready(true)
            },
            move |u| {
                auth_calls.lock().unwrap().push(format!("auth:{u}"));
                false
            },
        )
        .await;
        assert!(!opened_via_auth);
        assert_eq!(calls.lock().unwrap().as_slice(), [format!("auth:{url}")]);
    }
}

/// 停止进程内 webui server（若在运行）。返回状态串。
pub fn stop_server() -> String {
    let mut guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(handle) = guard.take() {
        handle.shutdown.send_replace(true);
        t(Msg::WebuiStopped).into_owned()
    } else {
        t(Msg::WebuiNotRunning).into_owned()
    }
}

// ============================================================================
// App 远程访问：进程内 server（无 token / 不开浏览器），配合 TUI `/app` 命令
// ============================================================================

/// `/app` 进程内 server 的默认端口。刻意错开 webui(13457)与独立守护(13456)，
/// 三者各占一端口、互不踩；被占时由 [bind_scanning] 向上扫描。
pub const APP_DEFAULT_PORT: u16 = atomcode_config::distribution::APP_PORT;

struct AppServerHandle {
    port: u16,
    host: String,
    abort: tokio::task::AbortHandle,
    shutdown: watch::Sender<bool>,
}

static APP_SERVER: std::sync::Mutex<Option<AppServerHandle>> = std::sync::Mutex::new(None);

/// 起一个进程内 server 供移动端 App 经中继访问，返回 `(bound_host, actual_port)`。
///
/// 与 `/webui` 的关键区别：
/// - **daemon 模式**（`webui_tokens=None` → `enforce_token=false`）：App 的 Cloud 模式
///   只发 `X-Atom-Token`（中继路由用），不发 `Authorization: Bearer`；鉴权边界落在
///   中继的 route token + 本机回环绑定（server 只听 127.0.0.1，仅本机隧道可达）。
/// - **不开浏览器**：App 用二维码配对，不需要打开网页。
///
/// `user_id`：可选，桌面端当前登录用户 id。传入后将启用 `X-Atom-User-Id` 请求头校验，
/// 确保请求来自同一账号的手机 App。
///
/// 与 `/webui` 共用 live hub 绑定的 Coding Runtime，所以 TUI / 浏览器 / App
/// 看到的是同一段对话并双向实时同步。
pub async fn ensure_app_server(
    host: &str,
    port: u16,
    user_id: Option<String>,
) -> Result<(String, u16), String> {
    // 复用仍在运行的实例（含其绑定地址/端口）。
    let reuse = {
        let guard = APP_SERVER.lock().unwrap();
        guard
            .as_ref()
            .filter(|h| !h.abort.is_finished())
            .map(|h| (h.port, h.host.clone()))
    };
    if let Some((p, h)) = reuse {
        return Ok((h, p));
    }

    let (listener, actual_port) = bind_scanning(host, port, 100).await.map_err(|e| {
        t(Msg::DaemonBindFailed {
            addr: &format!("{host}:{port}"),
            error: &format!("{e:#}"),
        })
        .into_owned()
    })?;
    let (shutdown, _) = watch::channel(false);
    let opts = ServerOpts {
        host: host.to_string(),
        port: actual_port,
        cli_override: CliOverride::default(),
        // 随主程序常驻，关闭 idle 看门狗。
        idle_timeout_secs: 0,
        startup_mode: SessionMode::Webui,
        // None → enforce_token=false（daemon 模式，不要 Bearer）。
        webui_tokens: None,
        // 进程内启动：抑制启动横幅，避免污染 TUI 画面。
        quiet: true,
        working_dir_override: std::env::current_dir().ok(),
        prebound_listener: Some(listener),
        owner_shutdown: Some(shutdown.clone()),
        app_user_id: user_id,
        // App 进程内启动器不写 token 文件（使用 require_app_user_id 校验）。
        daemon_token_file: None,
    };
    let task = tokio::spawn(async move {
        if let Err(e) = run_server(opts).await {
            eprintln!(
                "{}",
                t(Msg::WebAppServerError {
                    error: &e.to_string()
                })
            );
        }
    });
    {
        let mut guard = APP_SERVER.lock().unwrap();
        *guard = Some(AppServerHandle {
            port: actual_port,
            host: host.to_string(),
            abort: task.abort_handle(),
            shutdown,
        });
    }
    Ok((host.to_string(), actual_port))
}

/// 停止 `/app` 进程内 server（若在运行）。返回是否确实停了一个。
pub fn stop_app_server() -> bool {
    let mut guard = APP_SERVER.lock().unwrap();
    if let Some(handle) = guard.take() {
        handle.shutdown.send_replace(true);
        true
    } else {
        false
    }
}

// ============================================================================
// GET /tunnel/status — 远程访问探测（蒲公英 Oray PGY + 绑定可达性 + 二维码）
// ============================================================================

#[derive(serde::Serialize)]
struct PgyInfo {
    /// 本机是否装了蒲公英（应用 bundle 或 oray 守护进程存在）。
    installed: bool,
    /// 本机的蒲公英虚拟 IPv4；未连接/未分配时为 None。
    ipv4: Option<String>,
}

#[derive(serde::Serialize)]
struct TunnelStatus {
    relay_start_supported: bool,
    mode: &'static str,
    relay_error: Option<String>,
    /// server 绑定地址（127.0.0.1=仅本机；0.0.0.0/具体 IP=可被其它设备访问）。
    bind_host: String,
    port: u16,
    /// 是否可通过中继或非回环监听地址远程访问。
    reachable: bool,
    pgy: PgyInfo,
    /// 推荐的已鉴权远程 URL（中继优先）；不可用时 None。
    remote_url: Option<String>,
    /// remote_url 的二维码（SVG 字符串）；不可用时 None。
    qr_svg: Option<String>,
}

/// 从 ifconfig 文本抽出蒲公英候选虚拟 IP —— 纯函数，与系统解耦，可单测。
///
/// 蒲公英无 CLI、虚拟网段（默认 172.16/16）管理端可改，故不按具体网段匹配，
/// 改用两个结构性特征:接口 flags 含 `POINTOPOINT`（VPN 隧道网卡）且 `inet`
/// 属 RFC1918（`Ipv4Addr::is_private()`）。这天然排除 Tailscale 的 100.64/10
/// （CGNAT，非 RFC1918）与物理 en*（BROADCAST，非 POINTOPOINT）。
fn pgy_ipv4_candidates(ifconfig_output: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_p2p = false; // 当前接口块是否为 POINTOPOINT
    for line in ifconfig_output.lines() {
        // 接口块以非空白字符开头（如 `utun7: flags=...`）；缩进行是其属性。
        let is_header = line
            .chars()
            .next()
            .map(|c| !c.is_whitespace())
            .unwrap_or(false);
        if is_header {
            in_p2p = line.contains("POINTOPOINT");
            continue;
        }
        if !in_p2p {
            continue;
        }
        // 属性行示例:`\tinet 172.16.2.14 --> 172.16.2.14 netmask 0xfffffc00`
        if let Some(rest) = line.trim_start().strip_prefix("inet ") {
            if let Some(addr) = rest.split_whitespace().next() {
                if let Ok(ip) = addr.parse::<std::net::Ipv4Addr>() {
                    if ip.is_private() {
                        out.push(ip.to_string());
                    }
                }
            }
        }
    }
    out
}

/// 从一行日志里抽 `ip=<ipv4>`（蒲公英自报）。仅用于多候选消歧，loose 匹配即可——
/// 正确性最终由调用方 `candidates.contains(ip)` 兜底。
fn extract_ip_eq(line: &str) -> Option<String> {
    let idx = line.find("ip=")?;
    let rest = &line[idx + 3..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    let cand = &rest[..end];
    cand.parse::<std::net::Ipv4Addr>()
        .ok()
        .map(|_| cand.to_string())
}

/// 兜底:从蒲公英日志抓自报虚拟 IP（段无关、权威），取最后一条 `ip=`。
fn pgy_ipv4_from_log() -> Option<String> {
    let home = std::env::var_os("HOME")?;
    let dir = std::path::Path::new(&home).join("Library/Logs/PgyVisitor");
    let mut latest: Option<String> = None;
    for entry in std::fs::read_dir(&dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("log") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines() {
            if let Some(ip) = extract_ip_eq(line) {
                latest = Some(ip);
            }
        }
    }
    latest
}

/// 从候选网卡 IP + 日志自报 IP 决定最终虚拟 IP —— 纯函数，可单测。
/// 单候选直接用；零候选视为未连接；多候选（多 VPN 共存）用日志 IP 消歧，
/// 仍无法确定则 None（宁缺毋滥，不误报）。
fn pgy_pick_ipv4(candidates: Vec<String>, log_ip: Option<String>) -> Option<String> {
    match candidates.len() {
        1 => candidates.into_iter().next(),
        0 => None,
        _ => log_ip.filter(|ip| candidates.contains(ip)),
    }
}

/// 检测蒲公英是否安装（macOS）:应用 bundle 或 oray 守护进程 plist 存在。
fn pgy_installed() -> bool {
    if std::path::Path::new("/Applications/PgyVisitor_download.app").exists() {
        return true;
    }
    if let Ok(entries) = std::fs::read_dir("/Library/LaunchDaemons") {
        for e in entries.flatten() {
            if let Some(name) = e.file_name().to_str() {
                let n = name.to_ascii_lowercase();
                if n.starts_with("com.oray.") && n.contains("pgy") && n.ends_with(".plist") {
                    return true;
                }
            }
        }
    }
    false
}

/// 探测本机蒲公英状态（同步阻塞，调用方用 spawn_blocking 包裹）。
fn pgy_probe() -> PgyInfo {
    let installed = pgy_installed();
    let candidates = std::process::Command::new("ifconfig")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| pgy_ipv4_candidates(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    let ipv4 = pgy_pick_ipv4(candidates, pgy_ipv4_from_log());
    PgyInfo { installed, ipv4 }
}

fn relay_tunnel_status(
    bind_host: String,
    port: u16,
    url: Option<String>,
    error: Option<String>,
) -> TunnelStatus {
    let qr_svg = url
        .as_ref()
        .and_then(|url| qrcode::QrCode::new(url.as_bytes()).ok())
        .map(|code| {
            code.render::<qrcode::render::svg::Color>()
                .min_dimensions(200, 200)
                .quiet_zone(true)
                .build()
        });
    TunnelStatus {
        relay_start_supported: true,
        mode: "relay",
        relay_error: error,
        bind_host,
        port,
        reachable: url.is_some(),
        pgy: PgyInfo {
            installed: false,
            ipv4: None,
        },
        remote_url: url,
        qr_svg,
    }
}

#[cfg(test)]
mod relay_presentation_tests {
    use super::*;

    #[test]
    fn phone_dialog_keeps_the_exact_host_published_url() {
        let url = "https://relay.example/webui/?sync=1#relay=route-0123456789012345&token=token-0123456789012345";
        let status = relay_tunnel_status("127.0.0.1".into(), 13457, Some(url.into()), None);
        assert_eq!(status.remote_url.as_deref(), Some(url));
        assert!(status.reachable);
        assert!(status.qr_svg.is_some());
        let failed = relay_tunnel_status("127.0.0.1".into(), 13457, None, Some("offline".into()));
        assert!(failed.remote_url.is_none());
        assert!(failed.qr_svg.is_none());
        assert!(!failed.reachable);
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StartWebuiRelayRequest {}

/// Explicit, authenticated action; GET status never enables sharing.
async fn start_webui_relay(
    State(state): State<AppState>,
    Json(_): Json<StartWebuiRelayRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let starter = {
        let guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|h| h.port == state.bind_port && !h.abort.is_finished())
            .and_then(|h| h.relay_starter.clone())
    };
    let error = |status, message: String| (status, Json(serde_json::json!({"error": message})));
    let starter = starter.ok_or_else(|| {
        error(
            StatusCode::NOT_IMPLEMENTED,
            t(Msg::WebuiRelayNotHere).into_owned(),
        )
    })?;
    let url = starter()
        .await
        .map_err(|message| error(StatusCode::BAD_GATEWAY, message))?;
    Ok(Json(serde_json::json!({"url": url})))
}

/// GET /tunnel/status - 远程访问探测：绑定地址、蒲公英状态、远程 URL + 二维码。
async fn get_tunnel_status(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let relay = {
        let guard = WEBUI.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .filter(|h| h.port == state.bind_port)
            .map(|h| {
                (
                    h.relay_url.clone(),
                    h.relay_error.clone(),
                    h.relay_starter.is_some(),
                )
            })
    };
    let relay_start_supported = relay.as_ref().is_some_and(|(_, _, available)| *available);
    if let Some((url, error, _)) = relay.filter(|(url, error, _)| url.is_some() || error.is_some())
    {
        return Json(relay_tunnel_status(
            state.bind_host.clone(),
            state.bind_port,
            url,
            error,
        ));
    }
    let pgy = tokio::task::spawn_blocking(pgy_probe)
        .await
        .unwrap_or(PgyInfo {
            installed: false,
            ipv4: None,
        });

    let reachable = !is_loopback_authority(&state.bind_host);

    // 仅当 server 实际绑在「能从蒲公英网络访问的地址」上时，才给出远程 URL：
    // 0.0.0.0/:: 覆盖所有网卡，或显式绑到了该蒲公英 IP。
    let pgy_reachable = matches!(state.bind_host.as_str(), "0.0.0.0" | "::")
        || pgy.ipv4.as_deref() == Some(state.bind_host.as_str());

    // 复用请求自带的 token（与当前页面同一 token）拼远程 URL。Cookie 交接后
    // SPA 的请求把 token 放在 HttpOnly Cookie 里而非 Authorization 头，所以两处都取。
    let token = auth_token::token_from_header(
        headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok()),
    )
    .or_else(|| {
        auth_token::token_from_cookie(
            headers
                .get(axum::http::header::COOKIE)
                .and_then(|h| h.to_str().ok()),
            &state.webui_cookie_name,
        )
    });

    // Match the address selected by launch_webui for wildcard LAN binding.
    // A phone on the LAN does not require the optional Pgy VPN.
    let remote_ip = if matches!(state.bind_host.as_str(), "0.0.0.0" | "::") {
        primary_lan_ipv4().or_else(|| pgy.ipv4.clone())
    } else if reachable {
        Some(state.bind_host.clone())
    } else {
        None
    };
    let (remote_url, qr_svg) = match (&remote_ip, &token) {
        (Some(ip), Some(tok)) if reachable || pgy_reachable => {
            // sync=1：手机端扫码/打开后接入与 TUI 的实时同步会话（与本机
            // 自动打开浏览器的 URL 一致）。二维码由该 url 生成，故一并带上。
            let url = format!("http://{}:{}/?token={}&sync=1", ip, state.bind_port, tok);
            let qr = qrcode::QrCode::new(url.as_bytes()).ok().map(|code| {
                code.render::<qrcode::render::svg::Color>()
                    .min_dimensions(200, 200)
                    .quiet_zone(true)
                    .build()
            });
            (Some(url), qr)
        }
        _ => (None, None),
    };

    Json(TunnelStatus {
        relay_start_supported,
        mode: "lan",
        relay_error: None,
        bind_host: state.bind_host.clone(),
        port: state.bind_port,
        reachable,
        pgy,
        remote_url,
        qr_svg,
    })
}

// ============================================================================
// GET /skills — 列出 user-invocable 技能（webui 技能选择器）
// ============================================================================

/// Skill info for API response.
#[derive(serde::Serialize)]
pub struct SkillInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub description: String,
}

/// Local hooks inspection never rebinds or mutates the agent runtime.
async fn get_hooks(State(state): State<AppState>) -> impl IntoResponse {
    let cwd = state.project.read().await.working_dir.clone();
    match atomcode_capabilities::cc_hooks::inspection::command(
        &cwd,
        &atomcode_coding::config::product_dirs_from_env(),
        "list",
    )
    .await
    {
        Ok(value) => (StatusCode::OK, Json(value)),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":error})),
        ),
    }
}
#[derive(serde::Deserialize)]
struct HookTestBody {
    id: String,
}
async fn test_hook(
    State(state): State<AppState>,
    Json(body): Json<HookTestBody>,
) -> impl IntoResponse {
    let cwd = state.project.read().await.working_dir.clone();
    match atomcode_capabilities::cc_hooks::inspection::command(
        &cwd,
        &atomcode_coding::config::product_dirs_from_env(),
        &format!("test {}", body.id),
    )
    .await
    {
        Ok(value) => (StatusCode::OK, Json(value)),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":error})),
        ),
    }
}

/// GET /skills - List user-invocable skills for the current project.
async fn get_skills(State(state): State<AppState>) -> impl IntoResponse {
    let working_dir = { state.project.read().await.working_dir.clone() };
    // Standard home/project skill dirs, then installed-plugin skill dirs.
    // Keep this composition in the plugin integration layer so the shared
    // SkillRegistry remains independent of plugin storage.
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let registry = capability_admin::skill_registry(&dirs, &working_dir);
    #[derive(Serialize)]
    struct SkillRow {
        #[serde(flatten)]
        info: SkillInfo,
        removable: bool,
    }
    let skills: Vec<SkillRow> = registry
        .user_invocable()
        .into_iter()
        .map(|s| SkillRow {
            removable: state.enforce_token
                && capability_admin::owned_skill(dirs.user(), &s.source_path),
            info: SkillInfo {
                name: s.name.clone(),
                display_name: s.display_name.clone(),
                description: s.description.clone(),
            },
        })
        .collect();
    Json(skills)
}

// ============================================================================
// GET /fs/list — 目录列举端点（Task 15a）
// ============================================================================

/// 展开 `~`，返回路径（不校验存在性）。复用与 /cd 一致的展开规则。
pub fn normalize_dir_arg(arg: &str) -> PathBuf {
    // Only Windows interprets `\` as a separator. On POSIX a backslash is a
    // legal filename character (`/tmp/a\b`), so leave those untouched.
    #[cfg(windows)]
    let arg = arg.replace('\\', "/");

    if let Some(rest) = arg.strip_prefix('~') {
        if let Some(home) = atomcode_config::util::real_home_dir() {
            return home.join(rest.trim_start_matches('/'));
        }
    }

    // A `/C:\…`-shaped artifact (POSIX root prepended to a drive path) is not a
    // valid path anywhere; treat the leading slash as spurious. Windows-only:
    // `/C:/work` is a legitimate POSIX absolute path.
    #[cfg(windows)]
    let arg = if arg.len() > 2
        && arg.starts_with('/')
        && arg.as_bytes()[1].is_ascii_alphabetic()
        && arg.as_bytes()[2] == b':'
    {
        &arg[1..]
    } else {
        arg.as_str()
    };

    PathBuf::from(arg)
}

/// 列出某目录下的直接子目录名（不含文件、不递归、跳过隐藏目录）。
pub fn list_subdirs(dir: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                if !name.starts_with('.') {
                    out.push(name.to_string());
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

/// List regular (non-directory) files in `dir`, skipping hidden (`.`-prefixed)
/// entries. Used by the webui file picker to insert an absolute file path into
/// the chat input.
pub fn list_files(dir: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            if !name.starts_with('.') {
                out.push(name.to_string());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// System trees the file browser must not enumerate or create under.
///
/// `/fs/list` and `/fs/mkdir` take an absolute path from the page. The picker
/// needs the person's own files, not `/proc` or `/data/data`: those are only
/// useful to something that is not a folder picker, and enumerating them widens
/// what a compromised page can learn. This is an enumeration bound, not a
/// sandbox — the agent's own tools keep their full authority.
fn fs_browse_refused(path: &std::path::Path) -> Option<std::borrow::Cow<'static, str>> {
    let text = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let text = text.trim_end_matches('/');
    let denied: &[(&str, &str)] = if cfg!(windows) {
        &[
            ("c:/windows", ""),
            ("c:/program files", "Program Files"),
            ("c:/program files (x86)", "Program Files"),
        ]
    } else {
        &[
            ("/proc", "/proc"),
            ("/sys", "/sys"),
            ("/dev", "/dev"),
            ("/system", "/system"),
            ("/apex", "/apex"),
            ("/data/data", "/data/data"),
            ("/data/system", "/data/system"),
        ]
    };
    denied
        .iter()
        .find(|(prefix, _)| text == *prefix || text.starts_with(&format!("{prefix}/")))
        .map(|(_, label)| match *label {
            "" => t(Msg::WebWindowsDirectory),
            label => label.into(),
        })
}

#[cfg(test)]
mod fs_browse_tests {
    use super::fs_browse_refused;
    use std::path::Path;

    #[cfg(unix)]
    #[test]
    fn the_browser_refuses_system_trees() {
        for denied in [
            "/proc",
            "/proc/self/environ",
            "/sys/kernel",
            "/dev",
            "/system/bin",
            "/apex/com.android.runtime",
            "/data/data/com.example",
            "/data/system/users",
        ] {
            assert!(fs_browse_refused(Path::new(denied)).is_some(), "{denied}");
        }
        for allowed in ["/home/me/projects", "/storage/emulated/0/AtomCode", "/tmp"] {
            assert!(fs_browse_refused(Path::new(allowed)).is_none(), "{allowed}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_browser_refuses_system_trees() {
        for denied in [
            r"C:\Windows",
            r"C:\Windows\System32",
            r"C:\Program Files\App",
        ] {
            assert!(fs_browse_refused(Path::new(denied)).is_some(), "{denied}");
        }
        for allowed in [r"C:\Users\me\projects", r"D:\work"] {
            assert!(fs_browse_refused(Path::new(allowed)).is_none(), "{allowed}");
        }
    }
}

#[derive(serde::Deserialize)]
pub struct FsListQuery {
    pub path: String,
}

async fn fs_list(
    State(_state): State<AppState>,
    Query(q): Query<FsListQuery>,
) -> impl IntoResponse {
    // canonicalize 消解 `..`/符号链接；失败时退回展开后的路径。
    // Windows 上 canonicalize 会加 `\\?\` 扩展长度前缀，剥掉它，否则 webui
    // 拿到 `\\?\D:\path` 回传给 /cd，会与 TUI 的 `D:\path` 落进不同的会话 hash 桶。
    let expanded = normalize_dir_arg(&q.path);
    let dir = expanded.canonicalize().unwrap_or(expanded);
    let dir = atomcode_capabilities::pathnorm::strip_verbatim_path(&dir);
    if let Some(what) = fs_browse_refused(&dir) {
        return json_error(
            StatusCode::FORBIDDEN,
            t(Msg::WebRefusingBrowseFolderPickerWorksYour {
                what: &what.to_string(),
            })
            .into_owned(),
        )
        .into_response();
    }
    match list_subdirs(&dir) {
        Ok(dirs) => Json(serde_json::json!({
            "path": dir.to_string_lossy(),
            "dirs": dirs,
            // 文件列表供 webui 文件选择器使用；出错则空数组（不影响目录浏览）。
            "files": list_files(&dir).unwrap_or_default(),
            // 宿主平台：webui 路径归一化以此为准（Windows 宿主才改写 `\`）。
            "os": std::env::consts::OS,
        }))
        .into_response(),
        Err(e) => {
            // A bare OS message ("os error 123") gives the user nothing to
            // fix. Say what to check, keep the OS text as the detail.
            let msg = format!(
                "无法读取目录 / Cannot list this directory (check the drive letter and separators): {e}"
            );
            json_error(StatusCode::BAD_REQUEST, msg).into_response()
        }
    }
}

#[derive(serde::Deserialize)]
pub struct FsSearchQuery {
    pub path: String,
    /// The raw token typed after `@` (may embed a scope, e.g. `src/apply`).
    #[serde(default)]
    pub q: String,
    /// Match file and folder names only, for the workspace's file search. The
    /// `@` picker leaves this out and also matches the folders on the way.
    #[serde(default)]
    pub names: bool,
}

/// Core of [`fs_search`], split out so it can be unit-tested without spinning
/// the router: split the raw `@` token into `(scope_dir, filter)` and run the
/// SAME gitignore-aware index the TUI popup uses, then shape the matches as
/// JSON (`path` relative to `dir`, forward-slashed, dirs suffixed `/`). This is
/// what guarantees the webui `@`-mention picker matches the CLI exactly.
fn search_at_mention(dir: &std::path::Path, token: &str) -> Vec<serde_json::Value> {
    search_matches(file_search_cache().search(
        dir,
        token,
        atomcode_coding::config::product_dirs_from_env().project_dir_name(),
    ))
}

/// How many results a search by name returns.
const NAME_SEARCH_LIMIT: usize = 100;

/// The same index searched by name only: the matches, and whether there are
/// more than are returned.
fn search_by_name(dir: &std::path::Path, query: &str) -> (Vec<serde_json::Value>, bool) {
    let mut found = file_search_cache().find_named(
        dir,
        query,
        atomcode_coding::config::product_dirs_from_env().project_dir_name(),
        NAME_SEARCH_LIMIT + 1,
    );
    let more = found.len() > NAME_SEARCH_LIMIT;
    found.truncate(NAME_SEARCH_LIMIT);
    (search_matches(found), more)
}

fn file_search_cache() -> &'static mention_search::MentionSearchCache {
    static CACHE: std::sync::OnceLock<mention_search::MentionSearchCache> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| mention_search::MentionSearchCache::new(8))
}

fn search_matches(
    entries: Vec<atomcode_capabilities::file_index::Entry>,
) -> Vec<serde_json::Value> {
    entries
        .into_iter()
        .map(|e| serde_json::json!({ "path": e.rel_path, "is_dir": e.is_dir }))
        .collect()
}

/// Recursive, gitignore-aware `@`-mention search for the webui picker. Mirrors
/// the CLI popup by sharing `FileIndex` with the TUI (see [`search_at_mention`]).
/// The initial walk and cached filtering run on a blocking thread, so neither stalls the
/// async runtime. Path normalization matches [`fs_list`] so a match handed back
/// to `/cd`/`/fs/open` lands in the same session bucket.
async fn fs_search(
    State(_state): State<AppState>,
    Query(q): Query<FsSearchQuery>,
) -> impl IntoResponse {
    let expanded = normalize_dir_arg(&q.path);
    let dir = expanded.canonicalize().unwrap_or(expanded);
    let dir = atomcode_capabilities::pathnorm::strip_verbatim_path(&dir);
    // A SAF session's working directory is a synthetic root with nothing behind
    // it on disk, so the real-path walk below would find no matches at all — the
    // `@` picker was simply empty in that build. Search the granted tree over the
    // `FileSystem` seam instead. A real directory still takes the real path.
    if !dir.is_dir() {
        if let Some((matches, refusal)) = saf_search(&dir, &q.q).await {
            let mut body = serde_json::json!({
                "path": dir.to_string_lossy(),
                "matches": matches,
            });
            if let Some(message) = refusal {
                // The scope left the granted tree. Saying so is the point: an
                // empty list would read as "nothing matched" and send the
                // person looking in the wrong place.
                body["error"] = serde_json::Value::String(message);
            }
            return Json(body).into_response();
        }
    }
    let search_dir = dir.clone();
    let token = q.q.clone();
    let (matches, more) = tokio::task::spawn_blocking(move || {
        if q.names {
            search_by_name(&search_dir, &token)
        } else {
            (search_at_mention(&search_dir, &token), false)
        }
    })
    .await
    .unwrap_or_default();
    Json(serde_json::json!({
        "path": dir.to_string_lossy(),
        "matches": matches,
        "more": more,
    }))
    .into_response()
}

/// The `@`-mention search for a granted SAF tree, or `None` when this build has
/// no such world (or `dir` is outside it).
///
/// Same token grammar and same result shape as [`search_at_mention`], so the
/// webui picker does not learn a second protocol: `scope` narrows the start
/// directory, `filter` matches names.
///
/// The second element of the pair is a message when the search was **refused**
/// rather than empty: a scope that leaves the granted tree is an error, and the
/// caller should say so instead of showing an empty picker.
async fn saf_search(
    dir: &std::path::Path,
    token: &str,
) -> Option<(Vec<serde_json::Value>, Option<String>)> {
    let root = atomcode_capabilities::saf::installed_root()?;
    let backend = atomcode_capabilities::saf::installed_backend()?;
    // A path outside the granted tree is not ours to search.
    let relative = dir.strip_prefix(&root).ok()?;
    let (scope, filter) = atomcode_capabilities::file_index::split_token(token);
    let scope = relative.join(&scope);
    let scope = scope.to_string_lossy().replace('\\', "/");
    let world = atomcode_capabilities::saf::SafFs::read_only(root, backend);
    let matches = match atomcode_capabilities::saf::search_names(&world, &scope, &filter).await {
        Ok(matches) => matches,
        Err(error) => return Some((Vec::new(), Some(error.message))),
    };
    Some((
        matches
            .into_iter()
            .map(|(path, is_dir)| serde_json::json!({ "path": path, "is_dir": is_dir }))
            .collect(),
        None,
    ))
}

#[derive(serde::Deserialize)]
pub struct FsMkdirRequest {
    pub path: String,
}

#[derive(serde::Deserialize)]
pub struct FsOpenRequest {
    pub path: String,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Resolve a file to open: canonicalize (resolving `..` / symlinks) and require
/// the result to be an existing regular file. Deliberately matches the agent's
/// `open_file` reach — a turn can legitimately write files outside the session
/// workspace (the agent tools do not enforce containment), and those same files
/// appear as openable artifacts in the WebUI. The launcher
/// (`open_local_path`) only opens the system GUI opener and never returns file
/// contents, so relaxing the old workspace-containment check weakens no data
/// boundary. Directories and URLs are still refused, and relative paths
/// resolve against `root` (the owning session's working directory).
fn resolve_workspace_file(root: &std::path::Path, requested: &str) -> std::io::Result<PathBuf> {
    let requested = PathBuf::from(requested.trim());
    if requested.as_os_str().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            t(Msg::WebFilePathEmpty),
        ));
    }
    let root = std::fs::canonicalize(root)?;
    let unresolved = if requested.is_absolute() {
        requested
    } else {
        root.join(requested)
    };
    let target = std::fs::canonicalize(unresolved)?;
    if !target.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            t(Msg::WebRegularFilesOpened),
        ));
    }
    Ok(target)
}

fn resolve_session_workspace_file(
    sessions_root: &std::path::Path,
    current_root: &std::path::Path,
    requested: &str,
    session_id: Option<&str>,
    active_binding: Option<(&str, &std::path::Path)>,
) -> std::io::Result<PathBuf> {
    let root = match session_id.filter(|id| !id.trim().is_empty()) {
        Some(session_id) => match active_binding {
            Some((id, working_dir)) if id == session_id.trim() => working_dir.to_path_buf(),
            _ => {
                resolve_session_in_root(sessions_root, session_id.trim())
                    .map_err(|error| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            t(Msg::WebCannotResolveSessionWorkingDirectory {
                                error: &error.to_string(),
                            })
                            .into_owned(),
                        )
                    })?
                    .ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            t(Msg::WebSessionNotFound4),
                        )
                    })?
                    .meta
                    .working_dir
            }
        },
        None => current_root.to_path_buf(),
    };
    resolve_workspace_file(&root, requested)
}

/// Open a generated file from the WebUI. Like the agent's `open_file` tool, this
/// launches the default GUI opener for any existing regular file (`..` and
/// symlinks are resolved first); relative paths resolve against the owning
/// session's working directory, so files a turn wrote outside that directory
/// stay openable. The endpoint never accepts URLs or directories, and it never
/// returns file contents — only the opener's status message.
async fn fs_open(
    State(state): State<AppState>,
    Json(req): Json<FsOpenRequest>,
) -> impl IntoResponse {
    let current_root = state.project.read().await.working_dir.clone();
    let requested = req.path;
    let session_id = req.session_id.filter(|id| !id.trim().is_empty());
    let active_binding = crate::native_live::binding().ok();
    let resolved = tokio::task::spawn_blocking(move || {
        resolve_session_workspace_file(
            &NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env()),
            &current_root,
            &requested,
            session_id.as_deref(),
            active_binding
                .as_ref()
                .map(|binding| (binding.session_id.as_str(), binding.working_dir.as_path())),
        )
    })
    .await;
    let target = match resolved {
        Ok(Ok(target)) => target,
        Ok(Err(error)) => {
            let status = if error.kind() == std::io::ErrorKind::PermissionDenied {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            return json_error(
                status,
                t(Msg::WebCannotOpenFile {
                    error: &error.to_string(),
                })
                .into_owned(),
            )
            .into_response();
        }
        Err(error) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                t(Msg::WebFileResolutionTaskFailed {
                    error: &error.to_string(),
                })
                .into_owned(),
            )
            .into_response();
        }
    };
    match atomcode_capabilities::tools::open_local_path(&target).await {
        Ok(message) => {
            Json(serde_json::json!({ "success": true, "message": message })).into_response()
        }
        Err(message) => json_error(StatusCode::BAD_REQUEST, message).into_response(),
    }
}

async fn fs_mkdir(
    State(_state): State<AppState>,
    Json(req): Json<FsMkdirRequest>,
) -> impl IntoResponse {
    let dir = normalize_dir_arg(&req.path);
    if let Some(what) = fs_browse_refused(&dir) {
        return json_error(
            StatusCode::FORBIDDEN,
            t(Msg::WebRefusingCreateFolderUnder {
                what: &what.to_string(),
            })
            .into_owned(),
        )
        .into_response();
    }
    // New folders belong wherever the person is already browsing, so the parent
    // must exist: this endpoint is the picker's "new folder", not a way to
    // invent a tree anywhere the process can write.
    match dir.parent() {
        Some(parent) if parent.is_dir() => {}
        _ => {
            return json_error(
                StatusCode::BAD_REQUEST,
                t(Msg::WebCannotCreateParentFolderNotExist {
                    dir: &dir.display().to_string(),
                })
                .into_owned(),
            )
            .into_response()
        }
    }
    match std::fs::create_dir(&dir) {
        Ok(()) => {
            let canon = dir.canonicalize().unwrap_or(dir);
            // Strip the Windows `\\?\` prefix (parity with fs_list): the returned
            // path is round-tripped back into /cd, and an unstripped verbatim form
            // would split the session hash bucket.
            let canon = atomcode_capabilities::pathnorm::strip_verbatim_path(&canon);
            Json(serde_json::json!({ "path": canon.to_string_lossy() })).into_response()
        }
        // An existing folder is the answer the picker wants ("it is there").
        Err(_) if dir.is_dir() => Json(serde_json::json!({
            "path": dir.canonicalize().unwrap_or(dir).to_string_lossy()
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, format!("{e}")).into_response(),
    }
}

/// Options controlling how [`run_server`] builds and runs the API server.
///
/// Field types intentionally mirror the tuple returned by the binary's
/// `parse_daemon_args()` so the two stay in lock-step.
pub struct ServerOpts {
    /// Bind host (e.g. `127.0.0.1`). Non-loopback hosts emit a security warning.
    pub host: String,
    /// Bind port (e.g. `13456`).
    pub port: u16,
    /// Telemetry CLI override (e.g. `--no-telemetry`).
    pub cli_override: CliOverride,
    /// Idle timeout in seconds; `0` disables the idle-shutdown watchdog.
    pub idle_timeout_secs: u64,
    /// Session mode reported to telemetry on startup.
    pub startup_mode: SessionMode,
    /// WebUI token store. `None` disables API token authentication.
    pub webui_tokens: Option<auth_token::WebuiTokenStore>,
    /// 启动时的工作目录覆盖。进程内 `atomcode webui` 传入其启动 cwd，使 daemon
    /// 初始项目目录为用户实际运行命令的目录，而非 config 里陈旧的 default_workdir。
    /// 独立二进制 / VSCode 传 None（沿用 config 默认）。
    pub working_dir_override: Option<PathBuf>,
    /// 安静模式：不向 stdout/stderr 打印启动横幅（telemetry 状态、监听地址、API
    /// 端点清单等）。TUI 内 `/webui` 进程内启动时为 true，避免污染 ratatui 画面；
    /// 独立二进制为 false，保留完整启动信息。
    pub quiet: bool,
    /// 预绑定的监听器。进程内 webui 启动器先绑定端口（拿到真实端口、支持动态端口）
    /// 再传入，`run_server` 直接复用、跳过内部 bind。独立二进制传 None，照旧自行 bind。
    pub prebound_listener: Option<tokio::net::TcpListener>,
    /// Host-owned server lifetime. Stops HTTP connections without stopping the agent.
    pub owner_shutdown: Option<watch::Sender<bool>>,
    /// App 远程访问模式期望的 user_id。非空时 daemon 启用 `X-Atom-User-Id` 请求头校验。
    pub app_user_id: Option<String>,
    /// 独立/IDE daemon 模式：写入 `~/.atomcode/daemon-<port>.json` 的 token。
    /// `Some(token)` 时 `run_server` bind 成功后写文件、退出时删除。
    /// 进程内 webui / App 启动器传 None（不写文件）。
    pub daemon_token_file: Option<String>,
}

/// Build and run the axum server until a shutdown signal is received.
///
/// Shared by the standalone `atomcode-daemon` binary and (in the future) the
/// main `atomcode` program's in-process `/webui` server. This performs the full
/// bootstrap sequence (config load, telemetry init, repo-origin detection,
/// MCP registry init, `AppState` construction) before binding and serving.
///
/// Note: early bootstrap that is process-global (panic hook, Windows console
/// attach, legacy session migration) is handled by the binary's `main()` before
/// calling this; see `src/main.rs`.
/// Actionable message for a daemon bind failure. `atomcode daemon --port X` binds
/// the exact port (it does NOT scan), so `AddrInUse` means the daemon simply did
/// not start — most often because a JetBrains/VSCode plugin's daemon already holds
/// the conventional 13456. Point at the likely cause + the fix (`--port`), and flag
/// the `&`-backgrounding gotcha that hides this line (the user thinks it started
/// while it exited). Non-collision errors keep the plain form.
fn daemon_bind_failure_message(addr: &str, port: u16, err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::AddrInUse {
        let marker = crate::daemon_token_file::token_file_path(port);
        t(Msg::DaemonPortTaken {
            addr,
            port,
            marker: &marker.display().to_string(),
            error: &err.to_string(),
        })
        .into_owned()
    } else {
        t(Msg::WebFatalFailedBind {
            addr: &addr.to_string(),
            error: &err.to_string(),
        })
        .into_owned()
    }
}

/// The public WebUI surface: health, the page/token handoff and every static
/// or SPA response. Security headers belong to this assembly, not to a test's
/// copy of it, so a request test that uses this function fails if the layer is
/// ever dropped.
pub(crate) fn public_webui_router() -> Router<AppState> {
    // 公开路由（无需 token）：仅页面 + 静态资源 + 健康检查。页面必须可加载，
    // 其中 `/` 把首次访问的 `?token=` 交接成 HttpOnly Cookie（见 serve_webui_index），
    // 之后 SPA 的同源请求自动携带该 Cookie 完成鉴权。
    Router::new()
        // Health check
        .route("/health", get(health))
        // WebUI static assets + SPA fallback (Task 3/4). The `/` route
        // does the one-time-token → HttpOnly-cookie handoff (CWE-598); the
        // fallback serves SPA routes/assets and never carries a token.
        .route("/", axum::routing::get(serve_webui_index))
        .fallback(webui::serve_webui)
        .layer(axum::middleware::from_fn(webui::security_headers))
}

/// Whether startup should attempt the CodingPlan catalogue sync: only when a
/// token is on disk and the process is not offline.
fn startup_sync_wanted(logged_in: bool, offline: bool) -> bool {
    logged_in && !offline
}

/// Background restore of the CodingPlan model list at startup.
///
/// Uses stored credentials only: it never signs in, never claims a plan, and
/// writes nothing when the account holds no plan in force. Failures are logged
/// and otherwise ignored — a startup sync must not delay or break the server.
fn spawn_startup_model_sync() {
    let user_dir = atomcode_coding::config::product_dirs_from_env()
        .user()
        .to_path_buf();
    if !startup_sync_wanted(
        auth::is_logged_in(&user_dir),
        atomcode_config::config::offline::is_offline_active(),
    ) {
        return;
    }
    tokio::spawn(async move {
        // codingplan's client is `reqwest::blocking`.
        use atomcode_codingplan::refresh::{sync_catalog, Schedule};
        match tokio::task::spawn_blocking(move || {
            sync_catalog(&Config::default_path(), &user_dir, Schedule::Startup)
        })
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(%error, "CodingPlan startup sync failed"),
            Err(error) => tracing::warn!(%error, "CodingPlan startup task failed"),
        }
    });
}

pub async fn run_server(opts: ServerOpts) -> anyhow::Result<()> {
    run_server_inner(opts, false).await
}

/// Start the standalone daemon, resolving its process locale from the startup config.
pub async fn run_standalone_server(opts: ServerOpts) -> anyhow::Result<()> {
    run_server_inner(opts, true).await
}

/// What the config file asked for that is not in effect, for the terminal the
/// server was started from; `None` when all of it is.
fn config_startup_notice(loaded: Result<(Config, Vec<String>), String>) -> Option<String> {
    let warnings = match loaded {
        Ok((_, warnings)) => warnings,
        Err(unreadable) => return Some(unreadable),
    };
    let lines: Vec<String> = warnings.iter().map(|line| format!("  - {line}")).collect();
    (!lines.is_empty()).then(|| {
        t(Msg::CliSomeSettingsNotInEffect {
            config_path: &Config::default_path().display().to_string(),
            warning_list: &lines.join("\n"),
        })
        .into_owned()
    })
}

async fn run_server_inner(opts: ServerOpts, standalone: bool) -> anyhow::Result<()> {
    let root = atomcode_coding::config::product_dirs_from_env()
        .user()
        .to_path_buf();
    let executable = std::env::current_exe()?;
    let loaded = tokio::task::spawn_blocking(move || {
        atomcode_auth::git_ssh::unlock_registered(&root, &executable)
    })
    .await;
    if !matches!(loaded, Ok(Ok(_))) {
        eprintln!("{}", t(Msg::WebSshAutomaticKeyLoadingFailedUse));
    }
    use axum::routing::patch;

    let ServerOpts {
        host,
        port,
        cli_override,
        idle_timeout_secs,
        startup_mode,
        webui_tokens,
        quiet,
        working_dir_override,
        prebound_listener,
        owner_shutdown,
        daemon_token_file: token_file_token,
        ..
    } = opts;

    // Packages that ship native libraries (numpy's `libopenblas.so`) are only
    // importable if their `.libs` directory is on the loader path. Do it before
    // anything can spawn a tool, so a restart is enough to pick up an install
    // that happened in a previous session.
    packages::refresh_native_library_path();

    // Step 0: Security guardrail — refuse to start an UNAUTHENTICATED daemon on a
    // remotely-reachable bind. `--no-auth` + `0.0.0.0` exposes the full
    // agent-control / filesystem / config(API-key) API to anyone who can reach
    // the port (e.g. sibling pods), a cross-tenant RCE footgun. Fail closed; an
    // operator with real network isolation opts back in via the env var. The
    // prebound listener's REAL address wins over the `host` string so the guard
    // can't be fooled by a config value that diverges from the actual socket.
    let bound = effective_bind_host(&host, prebound_listener.as_ref());
    match evaluate_remote_no_auth_guard(
        webui_tokens.is_some(),
        &bound,
        std::env::var(ALLOW_REMOTE_NO_AUTH_ENV).ok().as_deref(),
    ) {
        RemoteNoAuthGuard::Safe => {}
        RemoteNoAuthGuard::AllowedWithWarning => {
            let msg = remote_no_auth_warn_message(&bound);
            tracing::warn!("{msg}");
            if !quiet {
                eprintln!("{msg}");
            }
        }
        RemoteNoAuthGuard::Refuse => {
            anyhow::bail!(remote_no_auth_refuse_message(&bound));
        }
    }

    // Step 1: Load config (R1.1, R1.5) — tolerate errors, fallback to default.
    // Also seed the offline verdict + note ONCE from config + env here, before
    // telemetry init and any tool/provider assembly (Step 4).
    let startup_config = match Config::load(&Config::default_path()) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::warn!(?e, "Failed to load config, using defaults");
            None
        }
    };
    if standalone {
        let config_language = startup_config.as_ref().and_then(|config| config.language);
        atomcode_i18n::product::set_locale(atomcode_i18n::product::resolve_initial_locale(
            None,
            config_language,
        ));
    }
    // Whoever started it from a terminal reads here what the page shows from
    // `GET /config`. After the locale: the lines are worded as they are read.
    if !quiet {
        if let Some(notice) = config_startup_notice(api_config::load_config_with_warnings()) {
            eprintln!("{}", t(Msg::CliWarning { notice: &notice }));
        }
    }
    // An embedded TUI has already published its live mode. A standalone daemon
    // seeds the same default before accepting chat/live requests.
    if native_live::binding().is_err() {
        live_api::live_set_mode(
            startup_config
                .as_ref()
                .and_then(|config| config.permissions.default_mode)
                .map(Into::into)
                .unwrap_or_default(),
        );
    }
    let cfg_telemetry = startup_config
        .as_ref()
        .map(|c| c.telemetry.clone())
        .unwrap_or_default();

    // Seed the offline verdict + note ONCE from config + env, before any tool/telemetry assembly.
    atomcode_config::config::offline::seed_offline_from_config(startup_config.as_ref());
    // Step 2: Resolve telemetry state (R1.2, R2.1-R2.3, R2.5)
    let resolved = resolve(
        cfg_telemetry.enabled,
        cfg_telemetry.endpoint.as_deref(),
        &cli_override,
        Config::config_dir(),
        &ProcessEnv,
        atomcode_config::config::offline::is_offline_active(),
    );

    // Step 3: Print telemetry status line (R2.6) — suppressed in quiet (TUI) mode.
    if !quiet {
        match &resolved.state {
            TelemetryState::Enabled => println!(
                "{}",
                atomcode_i18n::product::t(atomcode_i18n::product::Msg::TelemetryStatusEnabled)
            ),
            TelemetryState::Disabled(reason) => {
                println!(
                    "{}",
                    atomcode_i18n::product::t(
                        atomcode_i18n::product::Msg::TelemetryStatusDisabled {
                            reason: &reason.to_string(),
                        }
                    )
                )
            }
        }
    }

    // Step 4: Initialize telemetry runtime (R1.3, R1.6)
    let atomcode_dir = resolved.atomcode_dir.clone();
    let telemetry = Telemetry::init(resolved, env!("CARGO_PKG_VERSION").into());

    // Launch-level fallback mode (Ide for the standalone daemon, Webui for the
    // in-process webui). Per-request `daemon_scope` overrides this with the
    // client's X-AtomCode-Client mode; the fallback only kicks in for telemetry
    // emitted outside any per-request scope (e.g. an un-scoped spawned task),
    // which previously landed as `mode: null`.
    telemetry.set_default_mode(Some(startup_mode));

    // Step 4.5: Install panic hook (R9.1, R9.2, R9.3, R9.4)
    install_panic_hook(telemetry.clone());

    // Emit install_completed when daemon/webui is the first post-install entrypoint.
    telemetry.maybe_emit_install_completed(&atomcode_dir).await;

    // Step 5: Precompute repo_origin (R4.2)
    // Use the project working directory (from config or cwd) rather than the
    // raw process cwd, because VS Code may spawn the daemon with a cwd that
    // is not inside a git repository (e.g. the extension install directory).
    let project_state = init_project_state(working_dir_override);
    let repo_origin = detect_repo_origin(&project_state.working_dir);

    // Step 6: Seed account_id from stored auth (R4.3)
    telemetry.set_account_id(
        auth::get_stored_auth(atomcode_coding::config::product_dirs_from_env().user())
            .map(|a| a.user.id),
    );

    // Step 6.5: Restore the CodingPlan model catalogue for an account that is
    // already signed in. The list `/models` serves is read from config.toml,
    // which used to be written only by an explicit `/login`; someone who had
    // signed in before saw just the local defaults in a fresh webui until they
    // ran `/login` again. Fire-and-forget: never blocks startup, never fails
    // `/chat`, and does nothing when signed out or offline.
    spawn_startup_model_sync();

    // Step 7: Build AppState (R1.4)
    let shutdown_tx = owner_shutdown
        .clone()
        .unwrap_or_else(|| watch::channel(false).0);
    let shutdown_rx = shutdown_tx.subscribe();
    let last_activity = Arc::new(std::sync::atomic::AtomicI64::new(now_unix_ms()));
    let active_connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let project_store = Arc::new(RwLock::new(project_state));
    *DAEMON_PROJECT.lock().unwrap() = Some(project_store.clone());

    let terminals = workbench::Terminals::default();
    terminals.maintain(shutdown_tx.subscribe());
    let state = AppState {
        project: project_store,
        terminals,
        active_chats: ActiveChatRegistry::default(),
        compactions: Default::default(),
        login_sessions: Arc::new(RwLock::new(HashMap::new())),
        login_start_lock: Arc::new(Mutex::new(())),
        daemon_instance_id: Arc::from(uuid::Uuid::new_v4().to_string()),
        telemetry: telemetry.clone(),
        repo_origin: repo_origin.clone(),
        shutdown_tx: shutdown_tx.clone(),
        last_activity: last_activity.clone(),
        active_connections: active_connections.clone(),
        enforce_token: webui_tokens.is_some(),
        webui_tokens: webui_tokens.unwrap_or_default(),
        app_user_id: opts.app_user_id.unwrap_or_default(),
        pending_permissions: permission_bridge::PermissionResponders::new(),
        pending_user_inputs: permission_bridge::UserInputResponders::new(),
        bind_host: host.clone(),
        bind_port: port,
        // `port` here is the ACTUAL bound port (the enforce_token=true webui path
        // pre-binds via `bind_scanning` and passes its `local_addr` port), so two
        // instances get distinct cookie names.
        webui_cookie_name: auth_token::webui_cookie_name(port),
        cue_providers: api_cue::CueProviders::default(),
    };

    // IDE clients compare the very first /health response with their binary.
    // Start hashing before serving and let early probes await the same result.
    tokio::spawn(executable_sha256());
    let public = public_webui_router();

    // 受保护路由：所有数据/API 端点。默认下独立 daemon 与 IDE 守护进程同为
    // enforce_token=true（自持 token、写 `daemon-<port>.json`，客户端读该文件后作为
    // Bearer 携带）；只有 `--no-auth` 或 App 中继路径（webui_tokens=None）才
    // enforce_token=false，此时 auth_token.rs 的中间件直接放行。
    let protected = Router::new()
        .merge(api_schedule::routes(
            state.project.clone(),
            api_schedule::system_service(),
        ))
        // CUE — AI inline completion. The IDE extension asks here; the daemon
        // owns the credential, so the extension never holds a key.
        .merge(api_cue::routes())
        // Shutdown endpoint (R7.1)
        .route("/shutdown", post(shutdown_handler))
        // Session APIs
        .route("/sessions", get(get_all_sessions).post(create_session))
        .route("/sessions/by-working-dir", get(get_sessions_by_working_dir))
        .route("/sessions/search", get(search_sessions))
        .route("/sessions/interrupted", get(attention::interrupted))
        .route("/sessions/references", get(session_reference_candidates))
        .route("/sessions/resolve/:id", get(resolve_session))
        // Current project state (working directory)
        .route("/project", get(get_project_state))
        .route("/project/git-branch", get(git_branch::get))
        .route("/cd", post(change_dir))
        // Historical projects (from sessions directory)
        .route("/projects", get(get_projects))
        .route("/projects/:hash", patch(patch_project).delete(hide_project))
        .route("/projects/:hash/sessions", get(get_project_sessions))
        .route("/sessions/:id/messages", post(append_session_messages))
        .route(
            "/projects/:hash/sessions/:id",
            get(get_session_detail).delete(delete_session),
        )
        .route(
            "/projects/:hash/sessions/:id/activity",
            get(get_session_activity),
        )
        .route(
            "/projects/:hash/sessions/:id/transcript",
            get(get_session_transcript),
        )
        .route(
            "/projects/:hash/sessions/:id/todo-sources",
            get(get_todo_sources),
        )
        .route("/projects/:hash/sessions/:id/team", get(team_view::list))
        .route(
            "/projects/:hash/sessions/:id/team/:member",
            get(team_view::detail),
        )
        .route("/projects/:hash/sessions/:id/rename", patch(rename_session))
        .route(
            "/projects/:hash/sessions/:id/unread",
            post(attention::set_unread),
        )
        .route(
            "/projects/:hash/sessions/:id/interrupted/close",
            post(attention::close_interrupted),
        )
        .route("/projects/:hash/sessions/:id/repair", post(repair_session))
        // Model API
        .route("/models", get(get_models))
        .route(
            "/model-cards",
            get(|| async { Json(atomcode_capabilities::model_cards::catalog()) }),
        )
        // Chat API
        .merge(chat_message_routes())
        .route("/chat/stop", post(stop_chat))
        .route(
            "/chat/recap",
            post(api_recap::recap).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/chat/active", get(active_chat_sessions))
        .route("/chat/permission", post(chat_permission))
        .route("/chat/user-input", post(chat_user_input))
        .route(
            "/approval_mode",
            get(live_api::approval_mode_get).post(live_api::approval_mode_set),
        )
        // 远程访问状态（Tailscale 探测 + 绑定可达性 + 二维码）
        .route(
            "/tunnel/devices",
            get(webui_devices::list).post(webui_devices::enroll),
        )
        .route(
            "/tunnel/devices/:id",
            axum::routing::delete(webui_devices::revoke),
        )
        .route(
            "/tunnel/forget",
            axum::routing::delete(webui_devices::forget),
        )
        .route("/tunnel/status", get(get_tunnel_status))
        .route("/tunnel/start", post(start_webui_relay))
        // Live session API (阶段②)
        .route("/live", get(live_api::live_stream))
        .route("/live/stop", post(live_api::live_stop))
        .route(
            "/live/stop-turn",
            get(live_api::live_stoppable_turn).post(live_api::live_stop_turn),
        )
        .route("/live/release", post(live_api::live_release))
        .route("/live/permission", post(live_api::live_permission))
        .route("/live/user-input", post(live_api::live_user_input))
        .route(
            "/live/policy-intervention",
            post(live_api::live_policy_intervention_resolution),
        )
        .route("/live/provider", post(live_api::live_provider))
        .route("/live/mode", post(live_api::live_mode))
        .route("/live/cancel", post(live_api::live_cancel))
        .route("/live/queue/action", post(live_api::live_queue_action))
        .route("/live/goal/start", post(live_api::live_goal_start))
        .route("/live/goal/arm", post(live_api::live_goal_arm))
        .route("/live/goal/stop", post(live_api::live_goal_stop))
        .route("/live/goal/action", post(live_api::live_goal_action))
        .route("/live/compact", post(live_api::live_compact))
        .route("/live/command", post(live_api::live_command))
        .route("/live/mcp/trust", post(live_api::live_mcp_trust))
        .route(
            "/live/mcp/session",
            get(live_api::live_mcp_session_get).post(live_api::live_mcp_session_post),
        )
        .route("/command", post(commands::run_command))
        // Speech input for phones with no recogniser: what is available, and the
        // transcription itself. The audio is capped at a few minutes of speech.
        .route("/voice/capabilities", get(api_voice::capabilities))
        .route(
            "/voice/transcribe",
            post(api_voice::transcribe).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/live/followup",
            post(live_api::live_follow_up).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/live/persona",
            post(live_api::live_persona).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/chat/plugin-command-menu/answer",
            post(command_menu::answer).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/chat/plugin-command-menu",
            post(command_menu::open)
                .delete(command_menu::close)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/live/plugin-commands",
            get(live_api::list_plugin_commands)
                .post(live_api::run_plugin_command)
                .layer(DefaultBodyLimit::max(CHAT_REQUEST_BODY_LIMIT_BYTES)),
        )
        .route(
            "/live/spec",
            post(live_api::live_task_specs).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/live/patch",
            post(live_api::live_import_patch).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/live/switch_session",
            post(live_api::live_switch_session_endpoint),
        )
        .route(
            "/live/reasoning_effort",
            post(live_api::live_reasoning_effort),
        )
        // Skills API
        .route("/skills", get(get_skills))
        .route("/skills/installed", get(capability_admin::installed))
        .route(
            "/skills/market",
            get(skillhub::list)
                .post(skillhub::apply)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/capabilities/change",
            post(capability_admin::apply).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/plugins/dsh",
            get(api_dsh::list)
                .post(api_dsh::change)
                .layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/plugins/dsh/index",
            post(api_dsh::index).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/plugins/dsh/runtime",
            post(api_dsh::install_runtime).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/plugins/dsh/browser", get(api_dsh::browser))
        .route(
            "/plugins/dsh/browser/command",
            post(api_dsh::browser_command)
                .layer(DefaultBodyLimit::max(CHAT_REQUEST_BODY_LIMIT_BYTES)),
        )
        .route(
            "/plugins/dsh/browser/session",
            post(api_dsh::browser_session),
        )
        .route(
            "/plugins/dsh/browser/exchange",
            post(api_dsh::browser_exchange).layer(DefaultBodyLimit::max(17 * 1024 * 1024)),
        )
        .route("/hooks", get(get_hooks))
        .route(
            "/hooks/test",
            post(test_hook).layer(DefaultBodyLimit::max(4096)),
        )
        // Filesystem API
        .route("/fs/list", get(fs_list))
        .route("/fs/search", get(fs_search))
        .route("/fs/mkdir", post(fs_mkdir))
        .route("/fs/open", post(fs_open))
        // Git credentials: a phone has no prompt to type a token into, so the
        // caller hands one over here and git's `store` helper reads it.
        .route(
            "/git/credentials",
            get(git_credentials::list_credentials).post(git_credentials::store_credential),
        )
        .route(
            "/git/credentials/:host",
            delete(git_credentials::remove_credential),
        )
        // Git panel: the repository on disk is the only authority, so every
        // request asks git again. See `git_ops`.
        .route("/git/status", get(git_ops::status))
        .route("/git/diff", get(git_ops::diff))
        .route("/git/init", post(git_ops::init))
        .route("/git/stage", post(git_ops::stage))
        .route("/git/unstage", post(git_ops::unstage))
        .route("/git/commit", post(git_ops::commit))
        .route("/git/pull", post(git_ops::pull))
        .route("/git/push", post(git_ops::push))
        .route("/git/clone", post(git_ops::clone))
        // Runtime packages: installable toolchains that are NOT in the APK.
        // Android forbids execve from the data dir, so a package is a `.so` the
        // bundled `pluginhost` dlopens — see `packages`.
        .route("/packages", get(packages::list_packages))
        // 插件市场：清单来自独立仓库，包体位置由条目里的 artifact 决定。
        .route("/packages/market", get(market::market_index))
        // helper APK 的包体：插件页把它下载到本机，再交给系统安装器。
        .route(
            "/packages/market/helper",
            get(market::market_helper_download),
        )
        // 市场源可改：写进 config.toml 的 [market] base，重启后仍生效。
        .route("/packages/market/config", post(market::set_market_base))
        .route("/packages/helper", get(packages::helper_status))
        .route(
            "/packages/leftovers",
            get(packages::list_leftovers).delete(packages::clean_leftovers),
        )
        .route("/packages/health", get(packages::packages_health))
        .route(
            "/packages/discover/stream",
            get(package_discovery::discover_packages_stream),
        )
        .route("/packages/install", post(packages::install_package))
        .route(
            "/packages/install/stream",
            post(packages::install_package_stream),
        )
        .route("/packages/:name", delete(packages::remove_package))
        .route("/packages/:name/rollback", post(packages::rollback_package))
        .merge(workbench::routes())
        // MCP API
        .route("/mcp/status", get(mcp_status))
        .route("/mcp/reload", post(mcp_reload))
        // Config API (P0)
        .route("/config", get(api_config::get_config))
        .route("/config/reload", post(api_config::reload_config))
        .route(
            "/config/vision-preprocessor",
            post(api_config::set_vision_preprocessor),
        )
        .route(
            "/config/modes",
            get(api_config::get_mode_models).post(api_config::set_mode_models),
        )
        // Provider API (P0)
        .route(
            "/providers",
            get(api_provider::get_providers).post(api_provider::create_provider),
        )
        .route(
            "/providers/discover-models",
            post(api_provider::discover_models).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/provider-accounts",
            post(api_provider_accounts::create_account).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/provider-accounts/:account",
            patch(api_provider_accounts::edit_account)
                .delete(api_provider_accounts::delete_account),
        )
        .route(
            "/provider-accounts/:account/models",
            post(api_provider::create_account_models).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/provider-accounts/:account/probe",
            post(api_provider_accounts::probe_account),
        )
        .route(
            "/model-profiles/:id",
            patch(api_provider_accounts::edit_model).delete(api_provider_accounts::delete_model),
        )
        .route(
            "/model-profiles/:id/default",
            post(api_provider_accounts::set_default),
        )
        .route(
            "/providers/:name",
            patch(api_provider::patch_provider).delete(api_provider::delete_provider),
        )
        .route(
            "/providers/:name/default",
            post(api_provider::set_default_provider),
        )
        .route(
            "/providers/:name/thinking",
            patch(api_provider::patch_thinking),
        )
        // Auth API (P0)
        .route("/auth/status", get(api_auth::auth_status))
        .route("/auth/login/start", post(api_auth::auth_login_start))
        .route(
            "/auth/login/:login_id/poll",
            post(api_auth::auth_login_poll),
        )
        .route("/auth/login/:login_id", delete(api_auth::auth_login_cancel))
        .route("/auth/logout", post(api_auth::auth_logout))
        // CodingPlan API (P0)
        .route("/codingplan/setup", post(api_codingplan::codingplan_setup))
        .route(
            "/codingplan/usage/summary",
            get(api_codingplan::codingplan_usage_summary),
        )
        .route(
            "/codingplan/usage/daily",
            get(api_codingplan::codingplan_usage_daily),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_token::require_webui_token,
        ))
        // App 远程访问 user_id 校验（仅 /app 模式启用）。
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_token::require_app_user_id,
        ))
        // 跨源保护：CORS 只决定页面能读到什么，同站（同 IP 不同端口）的请求仍会
        // 带着 cookie 发出去，这一步是真正拦住副作用的地方——GET 带 Origin 时同样
        // 要查（有些 GET 自带副作用：helper 下载、录音清扫、包探测）。
        .route_layer(axum::middleware::from_fn_with_state(
            OriginGuard::for_server(&state),
            same_origin_guard,
        ));

    let active_chats = state.active_chats.clone();
    // Android has no system scheduler this app can register with, so a task that
    // comes due is fired from this process. Elsewhere the OS scheduler owns it and
    // this loop does not exist.
    #[cfg(target_os = "android")]
    schedule_runner::spawn(state.clone());
    let app = public
        .merge(protected)
        .with_state(state)
        .layer(axum::middleware::from_fn(activity_tracker_middleware))
        .layer(axum::Extension(last_activity.clone()))
        .layer(cors_layer())
        .layer(axum::middleware::from_fn(no_referrer));

    // Spawn idle timeout watchdog task
    spawn_idle_timeout_task(
        idle_timeout_secs,
        last_activity,
        active_connections,
        active_chats,
        shutdown_tx,
    );
    if !quiet {
        if idle_timeout_secs > 0 {
            println!(
                "{}",
                atomcode_i18n::product::t(atomcode_i18n::product::Msg::IdleTimeoutMinutes {
                    minutes: (idle_timeout_secs / 60) as usize,
                })
            );
        } else {
            println!(
                "{}",
                atomcode_i18n::product::t(atomcode_i18n::product::Msg::IdleTimeoutDisabled)
            );
        }
    }

    // Default to loopback-only for security. The daemon hosts chat / file-edit /
    // tool-execution endpoints that should not be reachable from another host on
    // the LAN without explicit configuration (PR #82 briefly broke this by
    // hard-coding 0.0.0.0; see commit `tianchang fix(daemon): harden daemon chat
    // access` for the original loopback-default rationale).
    //
    // Users can override the bind address via --host <ip>. When binding a
    // non-loopback address, a security warning is printed. For production use,
    // consider running a reverse proxy in front instead.
    let addr = format!("{host}:{port}");
    // 非 loopback 的安全警告即便在 quiet 模式也应输出（仅独立二进制可能触发，
    // 进程内 webui 恒为 127.0.0.1）。
    if host != "127.0.0.1" && host != "localhost" && host != "::1" {
        eprintln!(
            "{}",
            t(Msg::WebWarningBindingNonLoopbackAddressDaemon {
                host: &host.to_string()
            })
        );
    }
    // 启动横幅（监听地址 + API 端点清单）仅在非 quiet 模式打印。TUI 内 `/webui`
    // 走 quiet 路径，由 ensure_server_and_open 单独返回一行干净的浏览器地址。
    if !quiet {
        println!(
            "{}",
            atomcode_i18n::product::t(atomcode_i18n::product::Msg::DaemonListening { addr: &addr })
        );
        println!(
            "{}",
            atomcode_i18n::product::t(atomcode_i18n::product::Msg::DaemonApiEndpoints)
        );
        println!("{}", t(Msg::WebGetHealthHealthCheck));
        println!("{}", t(Msg::WebGetProjectGetCurrentWorkingDirectory));
        println!("{}", t(Msg::WebPostCdChangeWorkingDirectoryLike));
        println!("{}", t(Msg::WebGetProjectsListHistoricalProjects));
        println!("{}", t(Msg::WebGetProjectsHashSessionsListSessions));
        println!("{}", t(Msg::WebGetProjectsHashSessionsIdGet));
        println!("{}", t(Msg::WebDeleteProjectsHashSessionsIdDelete));
        println!("{}", t(Msg::WebPatchProjectsHashSessionsIdRename));
        println!("{}", t(Msg::WebPostProjectsHashSessionsIdRepair));
        println!("{}", t(Msg::WebGetSessionsListAllSessionsCross));
        println!("{}", t(Msg::WebGetSessionsSearchQKeywordSearch));
        println!("{}", t(Msg::WebGetModelsListAvailableModels));
        println!("{}", t(Msg::WebPostChatStreamChatResponseSse));
        println!("{}", t(Msg::WebGetConfigGetSanitizedConfig));
        println!("{}", t(Msg::WebPostConfigReloadReloadConfigDisk));
        println!("{}", t(Msg::WebGetProvidersListProviders));
        println!("{}", t(Msg::WebPostProvidersCreateReplaceProvider));
        println!("{}", t(Msg::WebPatchProvidersNamePartiallyUpdateProvider));
        println!("{}", t(Msg::WebDeleteProvidersNameDeleteProvider));
        println!("{}", t(Msg::WebPostProvidersNameDefaultSetDefault));
        println!("{}", t(Msg::WebPatchProvidersNameThinkingUpdateThinking));
        println!("{}", t(Msg::WebGetSkillsListUserInvocableSkills));
        println!("{}", t(Msg::WebGetAuthStatusAuthStatus));
        println!("{}", t(Msg::WebPostAuthLoginStartStartOauth));
        println!("{}", t(Msg::WebPostAuthLoginLoginIdPoll));
        println!("{}", t(Msg::WebDeleteAuthLoginLoginIdCancel));
        println!("  POST   /auth/logout                    - Logout");
        println!("{}", t(Msg::WebPostCodingplanSetupRunCodingplanSetup));
        println!("{}", t(Msg::WebGetCodingplanUsageSummaryCodingplanQuota));
        println!("{}", t(Msg::WebGetCodingplanUsageDailyCodingplanDaily));
        println!("{}", t(Msg::WebChangeDirectoryBody));
        println!("{}", t(Msg::WebPathPathProjectPathGoBack));
        println!("{}", t(Msg::WebChatRequestBody));
        println!("{}", t(Msg::WebMessageYourQuestionProviderOptional));
    }

    // Step 9: Bind listener (R4.1 gate). 进程内 webui 已预先绑定并传入 listener
    // （拿到真实端口、支持动态端口），此处直接复用、跳过内部 bind；独立二进制
    // 走 bind 分支，bind 失败仍按 R4.4 发 OpenAtomcode 再退出。
    let listener = match prebound_listener {
        Some(l) => l,
        None => match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("{}", daemon_bind_failure_message(&addr, port, &e));
                // Step 12: On bind failure, still emit OpenAtomcode (R4.4) then exit
                CurrentContext::scope(
                    CurrentContext {
                        mode: Some(startup_mode),
                        repo_origin: Some(repo_origin.clone()),
                        session_id: None,
                        ..CurrentContext::default()
                    },
                    || async {
                        telemetry.track(Event::OpenAtomcode {
                            dangerously_skip_permissions: false,
                        });
                    },
                )
                .await;
                telemetry.shutdown(Duration::from_millis(500)).await;
                std::process::exit(1);
            }
        },
    };

    // 独立/IDE daemon：把本地 token 落到 `~/.atomcode/daemon-<port>.json`（0600），
    // 供 VSCode / JetBrains 读取并作为 Bearer 携带。进程内启动器传 None，不写。
    let daemon_token_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    if let Some(ref token) = token_file_token {
        match daemon_token_file::write(daemon_token_port, std::process::id(), token) {
            Ok(p) => tracing::info!("daemon token file written: {}", p.display()),
            #[cfg(windows)]
            Err(e) => {
                let path = daemon_token_file::token_file_path(daemon_token_port);
                telemetry.shutdown(Duration::from_millis(500)).await;
                return Err(anyhow::Error::new(e).context(
                    t(Msg::WebFailedPublishPrivateDaemonTokenIde {
                        path: &path.display().to_string(),
                    })
                    .into_owned(),
                ));
            }
            #[cfg(not(windows))]
            Err(e) => tracing::warn!("failed to write daemon token file: {e}"),
        }
    }

    // Steps 10-11: Enter CurrentContext scope and emit OpenAtomcode (R4.1, R4.2)
    CurrentContext::scope(
        CurrentContext {
            mode: Some(startup_mode),
            repo_origin: Some(repo_origin.clone()),
            session_id: None,
            ..CurrentContext::default()
        },
        || async {
            telemetry.track(Event::OpenAtomcode {
                dangerously_skip_permissions: false,
            });
        },
    )
    .await;

    // Step 13: Serve with graceful shutdown (R10.1-R10.5)
    serve_http(listener, app, shutdown_rx, owner_shutdown)
        .await
        .unwrap_or_else(|e| tracing::error!(?e, "axum::serve error"));

    if token_file_token.is_some() {
        daemon_token_file::remove(daemon_token_port);
    }

    // Step 14: Final telemetry flush before process exit (R10.2-R10.5)
    telemetry.shutdown(Duration::from_millis(500)).await;

    Ok(())
}

#[cfg(test)]
mod fs_list_tests {
    use super::*;

    #[test]
    fn expands_tilde() {
        if let Some(home) = atomcode_config::util::real_home_dir() {
            assert_eq!(normalize_dir_arg("~"), home);
            assert_eq!(normalize_dir_arg("~/x"), home.join("x"));
        }
    }

    #[test]
    fn normalizes_backslashes_and_concat_artifacts() {
        // Windows-only shapes: backslash separators and the `/C:\…` artifact
        // the webui used to produce from a backslash path. On POSIX these are
        // left untouched — `\` and `/C:` are legal there.
        #[cfg(windows)]
        {
            assert_eq!(
                normalize_dir_arg("C:\\Users\\x"),
                PathBuf::from("C:/Users/x")
            );
            assert_eq!(
                normalize_dir_arg("/C:\\Users\\x"),
                PathBuf::from("C:/Users/x")
            );
        }
        #[cfg(not(windows))]
        {
            assert_eq!(
                normalize_dir_arg("C:\\Users\\x"),
                PathBuf::from("C:\\Users\\x")
            );
            assert_eq!(
                normalize_dir_arg("/C:\\Users\\x"),
                PathBuf::from("/C:\\Users\\x")
            );
        }
        // POSIX paths pass through unchanged on every platform.
        assert_eq!(normalize_dir_arg("/home/u"), PathBuf::from("/home/u"));
    }

    #[test]
    fn lists_subdirs_of_temp() {
        // create a temp dir with a child dir + a file; expect only the child dir name
        let base =
            std::env::temp_dir().join(format!("atomcode_fslist_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(base.join("childdir"));
        let _ = std::fs::write(base.join("afile.txt"), b"x");
        let dirs = list_subdirs(&base).unwrap();
        assert!(dirs.contains(&"childdir".to_string()));
        assert!(!dirs.iter().any(|d| d == "afile.txt"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn errors_on_missing_dir() {
        assert!(list_subdirs(std::path::Path::new("/no/such/dir/xyz123")).is_err());
    }

    #[test]
    fn workspace_file_resolution_accepts_files_and_rejects_directories() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("artifact.md"), "ok").unwrap();
        std::fs::write(temp.path().join("outside.md"), "no").unwrap();

        assert_eq!(
            resolve_workspace_file(&workspace, "artifact.md").unwrap(),
            std::fs::canonicalize(workspace.join("artifact.md")).unwrap()
        );
        // Files outside the workspace stay openable: a turn may legitimately
        // write paths outside the session working directory, and those same
        // files surface as artifacts in the WebUI.
        assert_eq!(
            resolve_workspace_file(&workspace, "../outside.md").unwrap(),
            std::fs::canonicalize(temp.path().join("outside.md")).unwrap()
        );
        // Directories are still refused — only regular files can be opened.
        assert_eq!(
            resolve_workspace_file(&workspace, ".").unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }

    #[cfg(unix)]
    #[test]
    fn workspace_file_resolution_follows_symlinks_to_regular_files() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let outside = temp.path().join("outside.md");
        std::fs::write(&outside, "no").unwrap();
        symlink(&outside, workspace.join("link.md")).unwrap();

        // Symlinks resolve to their real target; a regular file reachable
        // through a link (even outside the workspace) is openable.
        assert_eq!(
            resolve_workspace_file(&workspace, "link.md").unwrap(),
            std::fs::canonicalize(&outside).unwrap()
        );
    }

    #[test]
    fn workspace_file_resolution_uses_the_owning_sessions_working_directory() {
        use atomcode_capabilities::session::{
            PresentationFile, SessionManager, SessionMeta, StorageOwner,
        };

        let temp = tempfile::tempdir().unwrap();
        let sessions_root = temp.path().join("sessions");
        let current = temp.path().join("current");
        let session_workspace = temp.path().join("session-workspace");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::create_dir_all(&session_workspace).unwrap();
        std::fs::write(session_workspace.join("artifact.md"), "ok").unwrap();

        let manager = SessionManager::with_root(sessions_root.join("0000000000000000"));
        let lease = manager.acquire_lease("session-1").unwrap();
        let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
            atomcode_kernel::message::Message::user("fixture"),
        ]);
        let mut meta = SessionMeta::new("session-1", session_workspace.to_string_lossy(), 1);
        meta.owner = StorageOwner::Native;
        meta.message_count = 1;
        manager
            .commit_native_import(
                &lease,
                Some(&snapshot),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();

        // The live runtime still owns the lease here, so disk catalog discovery
        // may be unavailable (especially under mandatory Windows locks). Its
        // authoritative binding must still make the produced file openable.
        assert_eq!(
            resolve_session_workspace_file(
                &sessions_root,
                &current,
                "artifact.md",
                Some("session-1"),
                Some(("session-1", &session_workspace)),
            )
            .unwrap(),
            std::fs::canonicalize(session_workspace.join("artifact.md")).unwrap()
        );
        drop(lease);

        assert_eq!(
            resolve_session_workspace_file(
                &sessions_root,
                &current,
                "artifact.md",
                Some("session-1"),
                None,
            )
            .unwrap(),
            std::fs::canonicalize(session_workspace.join("artifact.md")).unwrap()
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tool_result_images_preserve_wire_order_mime_and_failed_status() {
        let mut projector = ChatRuntimeProjector::default();
        let event = atomcode_kernel::event::AgentEvent::ToolResult {
            result: atomcode_kernel::tool::ToolResult {
                call_id: "picture-call".into(),
                content: "captured".into(),
                is_error: true,
                images: vec![
                    atomcode_kernel::message::ImageContent {
                        data: "FIRST".into(),
                        media_type: "image/png".into(),
                    },
                    atomcode_kernel::message::ImageContent {
                        data: "SECOND".into(),
                        media_type: "image/jpeg".into(),
                    },
                ],
            },
        };
        let json = serde_json::to_value(&projector.project_agent(event)[0]).unwrap();
        assert_eq!(json["images"][0]["data"], "FIRST");
        assert_eq!(json["images"][1]["data"], "SECOND");
        assert_eq!(json["images"][1]["media_type"], "image/jpeg");
        assert_eq!(json["success"], false);
        assert_eq!(json["output"], "captured");
        assert_eq!(json["id"], "picture-call");
    }

    use super::*;

    /// The messages of a session with the log its storage holds, if any.
    fn merge_catalog_session_messages_for_display(
        session: &crate::legacy_convert::CatalogSessionView,
        turn_timestamps: &TurnTimestamps,
        storage: Option<&NativeSessionManager>,
        include_reasoning: bool,
    ) -> anyhow::Result<Vec<MessageInfo>> {
        let own = NativeSessionManager::for_project(
            std::path::Path::new(&session.meta.working_dir),
            &atomcode_coding::config::product_dirs_from_env(),
        );
        let storage = storage.unwrap_or(&own);
        let log = storage.load_events(&session.meta.id).ok();
        merge_session_messages_for_display(
            session,
            turn_timestamps,
            storage,
            log.as_deref(),
            include_reasoning,
        )
    }

    /// A page following a session another process runs asks every few seconds: while
    /// nothing changed it is told so, instead of being sent the whole page again.
    #[tokio::test]
    async fn a_page_that_has_a_session_is_told_when_it_did_not_change() {
        use atomcode_kernel::session::{LoggedEvent, SessionEvent};
        let _home = ScopedChatHome::new();
        let project = tempfile::tempdir().unwrap();
        let dirs = atomcode_coding::config::product_dirs_from_env();
        let manager = NativeSessionManager::for_project(project.path(), &dirs);
        let lease = manager.acquire_lease("followed").unwrap();
        let header = atomcode_kernel::session::SessionHeader::new("followed");
        let mut meta = atomcode_capabilities::session::SessionMeta::new(
            "followed",
            project.path().to_string_lossy(),
            0,
        );
        meta.owner = atomcode_capabilities::session::StorageOwner::Native;
        meta.name = "followed".into();
        manager
            .create_event_session(&lease, &header, &meta)
            .unwrap();
        let say = |seq: u64, text: &str| {
            let event = |seq, event| LoggedEvent {
                seq,
                at: 1_000 + seq,
                event,
            };
            let said = SessionEvent::UserMessage {
                turn: seq,
                text: text.into(),
                images: vec![],
            };
            let events = [
                event(seq, SessionEvent::TurnStart { turn: seq }),
                event(seq + 1, said),
            ];
            manager.append_events(&lease, &events).unwrap();
        };
        let settle = || {
            let then = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
            for file in std::fs::read_dir(manager.root()).unwrap().flatten() {
                if file.file_type().unwrap().is_file() {
                    let file = std::fs::File::options()
                        .append(true)
                        .open(file.path())
                        .unwrap();
                    file.set_modified(then).unwrap();
                }
            }
        };
        let hash = NativeSessionManager::project_hash(project.path(), &dirs);
        let ask = |known: Option<String>| {
            let path = Path((hash.clone(), "followed".to_string()));
            async move {
                let query = DisplayHistoryQuery {
                    recent: true,
                    known,
                    ..Default::default()
                };
                let body = get_session_detail(path, Query(query)).await.into_body();
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()
            }
        };

        say(1, "first");
        settle();
        let page = ask(None).await;
        assert_eq!(page["messages"][0]["content"], "first", "{page}");
        assert_eq!(page["messages"][0]["created_at"], 1_001, "{page}");
        assert_eq!(page["summary_count"], 0);
        let mark = page["mark"].as_str().expect("a settled session has one");

        let same = ask(Some(mark.into())).await;
        assert_eq!(same, serde_json::json!({ "unchanged": true }));

        say(3, "second");
        let next = ask(Some(mark.into())).await;
        assert_eq!(next["messages"][1]["content"], "second", "{next}");
        assert!(next["mark"].is_null(), "written a moment ago: {next}");
    }

    #[test]
    fn chat_projector_counts_the_lines_an_edit_changed() {
        use atomcode_kernel::event::AgentEvent;
        let mut projector = ChatRuntimeProjector::default();
        let mut finish = |id: &str, name: &str| {
            projector.project_agent(AgentEvent::ToolStarted {
                call: atomcode_kernel::tool::ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: "{}".into(),
                },
            });
            projector.project_agent(AgentEvent::ToolResult {
                result: atomcode_kernel::tool::ToolResult {
                    call_id: id.into(),
                    content: "Edited a.rs (1 replacement)\n@@ -1 +1,2 @@\n-a\n+b\n+c".into(),
                    is_error: false,
                    images: Vec::new(),
                },
            })
        };
        assert!(matches!(
            finish("e1", "edit_file").as_slice(),
            [ChatEvent::ToolCallResult { diff_stats: Some(stats), .. }]
                if (stats.additions, stats.deletions) == (2, 1)
        ));
        assert!(matches!(
            finish("b1", "bash").as_slice(),
            [ChatEvent::ToolCallResult {
                diff_stats: None,
                ..
            }]
        ));
    }

    #[test]
    fn a_reply_that_goes_on_by_itself_is_no_warning() {
        use atomcode_kernel::event::AgentEvent;
        let mut projector = ChatRuntimeProjector::default();
        for event in [
            AgentEvent::OutputTruncationRecovery {
                attempt: 1,
                max_attempts: 2,
                reason: None,
            },
            AgentEvent::StreamRecovery {
                attempt: 1,
                max_attempts: 2,
                recovered: false,
            },
        ] {
            let events = projector.project_agent(event);
            assert!(events.is_empty(), "{events:?}");
        }
    }

    #[test]
    fn a_failed_request_is_explained_and_its_original_error_kept() {
        let mut projector = ChatRuntimeProjector::default();
        let raw = "HTTP 401: invalid API key";
        let events = projector.project_agent(atomcode_kernel::event::AgentEvent::Error {
            message: raw.into(),
            http_status: Some(401),
            code: None,
            retryable: Some(false),
            retry_after_secs: None,
            ends_turn: true,
        });
        assert!(
            matches!(
                events.as_slice(),
                [ChatEvent::Warning { message }]
                    if message.contains("/provider") && message.ends_with(raw)
            ),
            "{events:?}"
        );
    }

    #[test]
    fn live_cursor_reads_http_projection_with_internal_preamble() {
        use atomcode_capabilities::session::{PresentationFile, SessionMeta};
        use atomcode_kernel::message::{Message, SessionSnapshot};
        let temp = tempfile::tempdir().unwrap();
        let storage = NativeSessionManager::with_root(temp.path().to_path_buf());
        let mut raw = vec![atomcode_capabilities::reminder::synthetic_system_reminder(
            "internal",
        )];
        for i in 0..20 {
            raw.push(Message::user(format!("question {i}")));
            raw.push(Message::assistant(format!("answer {i}"), vec![]));
        }
        let session = crate::legacy_convert::CatalogSessionView {
            snapshot: SessionSnapshot::new(raw),
            meta: SessionMeta::new("live-paging", "/project", 1),
            presentation: PresentationFile::default(),
        };
        let mut live = session.snapshot.clone();
        live.messages
            .insert(0, Message::system("request-only context"));
        let timestamps = TurnTimestamps::new();
        let mut recent =
            live_session_messages_for_display(&live, &session, &timestamps, &storage, None)
                .unwrap()
                .unwrap();
        let cursor = display_history::window("project/live-paging", &mut recent, None)
            .unwrap()
            .unwrap();
        let mut http = merge_catalog_session_messages_for_display(
            &session,
            &timestamps,
            Some(&storage),
            false,
        )
        .unwrap();
        display_history::window("project/live-paging", &mut http, Some(&cursor)).unwrap();
        assert_eq!(recent[0].content, "question 12");
        assert_eq!(http.last().unwrap().content, "answer 11");
        live.messages
            .push(Message::assistant("still generating", vec![]));
        assert!(
            live_session_messages_for_display(&live, &session, &timestamps, &storage, None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn display_filter_preserves_snapshot_anchor_coordinates() {
        use atomcode_capabilities::session::{
            DisplayAnchor, PresentationEntry, PresentationFile, PresentationRole, SessionMeta,
            TurnStat,
        };
        use atomcode_kernel::message::{Message, SessionSnapshot};

        let mut meta = SessionMeta::new("anchor-test", "/project", 1);
        meta.turn_stats.push(TurnStat {
            after_message: 2,
            position_valid: true,
            turn_id: 1,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 1,
            total_tokens: 1,
            errored: false,
            used_tokens: 1,
            ctx_window: 1_000,
            model_usage: Vec::new(),
        });
        let session = crate::legacy_convert::CatalogSessionView {
            snapshot: SessionSnapshot::new(vec![
                atomcode_capabilities::reminder::synthetic_system_reminder("internal"),
                Message::user("real user"),
                Message::assistant("real assistant", vec![]),
            ]),
            meta,
            presentation: PresentationFile {
                v: atomcode_capabilities::session::presentation::PRESENTATION_VERSION,
                entries: vec![PresentationEntry {
                    anchor: DisplayAnchor::AfterTurn { turn_id: 1 },
                    role: PresentationRole::Assistant,
                    text: "anchored display".into(),
                }],
            },
        };

        let displayed = merge_catalog_session_messages_for_display(
            &session,
            &TurnTimestamps::new(),
            None,
            false,
        )
        .unwrap();
        let text = displayed
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>();
        assert_eq!(text, ["real user", "anchored display", "real assistant"]);
    }

    #[test]
    fn display_projection_uses_persisted_turn_timestamps() {
        use atomcode_capabilities::session::{PresentationFile, SessionMeta, TurnStat};
        use atomcode_kernel::message::{Message, SessionSnapshot};

        let mut meta = SessionMeta::new("timestamp-test", "/project", 1);
        let stat = |turn_id, after_message| TurnStat {
            after_message,
            position_valid: true,
            turn_id,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 1,
            total_tokens: 1,
            errored: false,
            used_tokens: 1,
            ctx_window: 1_000,
            model_usage: Vec::new(),
        };
        meta.turn_stats = vec![stat(1, 2), stat(2, 4)];
        let mut session = crate::legacy_convert::CatalogSessionView {
            snapshot: SessionSnapshot::new(vec![
                Message::user("first"),
                Message::assistant("one", vec![]),
                Message::user("second"),
                Message::assistant("two", vec![]),
            ]),
            meta,
            presentation: PresentationFile::default(),
        };
        let timestamps = TurnTimestamps::from([
            (
                1,
                TurnTimestamp {
                    started_at: Some(1_699_999_990_000),
                    completed_at: Some(1_700_000_000_000),
                },
            ),
            (
                2,
                TurnTimestamp {
                    started_at: Some(1_700_000_090_000),
                    completed_at: Some(1_700_000_100_000),
                },
            ),
        ]);

        let mut live_messages: Vec<_> = session
            .snapshot
            .messages
            .iter()
            .map(MessageInfo::from_kernel)
            .collect();
        attach_snapshot_message_timestamps(
            &mut live_messages,
            &session.snapshot,
            &session.meta,
            &timestamps,
        );
        assert_eq!(live_messages[0].created_at, Some(1_699_999_990_000));
        assert_eq!(live_messages[1].created_at, Some(1_700_000_000_000));
        assert_eq!(live_messages[2].created_at, Some(1_700_000_090_000));
        assert_eq!(live_messages[3].created_at, Some(1_700_000_100_000));

        let displayed =
            merge_catalog_session_messages_for_display(&session, &timestamps, None, false).unwrap();
        assert_eq!(displayed[0].created_at, Some(1_699_999_990_000));
        assert_eq!(displayed[1].created_at, Some(1_700_000_000_000));
        assert_eq!(displayed[2].created_at, Some(1_700_000_090_000));
        assert_eq!(displayed[3].created_at, Some(1_700_000_100_000));
        // The same projection serves HTTP browsing and live snapshots. An open
        // turn keeps its real start clock, never a fabricated completion clock.
        let mut running = timestamps.clone();
        running.get_mut(&2).unwrap().completed_at = None;
        session.meta.turn_stats.pop(); // Current human input has no completed TurnStat yet.
        attach_snapshot_message_timestamps(
            &mut live_messages,
            &session.snapshot,
            &session.meta,
            &running,
        );
        assert_eq!(live_messages[2].created_at, Some(1_700_000_090_000));
        assert_eq!(live_messages[3].created_at, None);
        let displayed =
            merge_catalog_session_messages_for_display(&session, &running, None, false).unwrap();
        assert_eq!(displayed[1].created_at, Some(1_700_000_000_000));
        assert_eq!(displayed[2].created_at, Some(1_700_000_090_000));
        assert_eq!(displayed[3].created_at, None);
        running.insert(
            3,
            TurnTimestamp {
                started_at: Some(1_700_000_095_000),
                completed_at: None,
            },
        );
        assert_eq!(
            snapshot_message_timestamp(
                &session.meta,
                &session.snapshot.messages[2],
                2,
                &running,
                None
            ),
            None,
            "ambiguous open turns must not manufacture a start clock"
        );
        running.remove(&3);
        session.meta.turn_stats[0].position_valid = false;
        assert_eq!(
            snapshot_message_timestamp(
                &session.meta,
                &session.snapshot.messages[2],
                2,
                &running,
                None
            ),
            None,
            "a rewritten positional prefix is not a reliable clock boundary"
        );
    }

    #[test]
    fn display_reasoning_is_opt_in_and_bound_to_its_assistant() {
        use atomcode_capabilities::session::{PresentationFile, SessionMeta};
        use atomcode_kernel::message::{Message, SessionSnapshot};
        let mut first = Message::assistant("first", vec![]);
        first.reasoning = Some("late".into());
        let session = crate::legacy_convert::CatalogSessionView {
            snapshot: SessionSnapshot::new(vec![
                Message::user("task"),
                first,
                Message::assistant("answer", vec![]),
            ]),
            meta: SessionMeta::new("reasoning-display", "/project", 1),
            presentation: PresentationFile::default(),
        };
        let project = |include| {
            let messages = merge_catalog_session_messages_for_display(
                &session,
                &TurnTimestamps::new(),
                None,
                include,
            )
            .unwrap();
            serde_json::to_value(messages).unwrap()
        };
        assert!(project(false)[1].get("reasoning").is_none());
        let full = project(true);
        assert_eq!(full[1]["reasoning"], "late");
        assert!(full[2].get("reasoning").is_none());
    }

    #[test]
    fn display_filter_keeps_assistant_explanations_of_reminder_markup() {
        use atomcode_capabilities::session::{
            DisplayAnchor, PresentationEntry, PresentationFile, PresentationRole, SessionMeta,
        };
        use atomcode_kernel::message::{Message, SessionSnapshot};

        let wrapped = atomcode_capabilities::reminder::system_reminder("example");
        let session = crate::legacy_convert::CatalogSessionView {
            snapshot: SessionSnapshot::new(vec![Message::assistant(&wrapped, vec![])]),
            meta: SessionMeta::new("assistant-wrapper", "/project", 1),
            presentation: PresentationFile {
                v: atomcode_capabilities::session::presentation::PRESENTATION_VERSION,
                entries: vec![PresentationEntry {
                    anchor: DisplayAnchor::AtStart,
                    role: PresentationRole::Assistant,
                    text: wrapped.clone(),
                }],
            },
        };

        let displayed = merge_catalog_session_messages_for_display(
            &session,
            &TurnTimestamps::new(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(displayed.len(), 2);
        assert!(displayed.iter().all(|message| message.content == wrapped));
    }

    #[test]
    fn display_projection_preserves_hidden_user_interruption_provenance() {
        use atomcode_capabilities::session::{PresentationFile, SessionMeta};
        use atomcode_kernel::message::{Message, SessionSnapshot, USER_INTERRUPTION_ORIGIN};

        let session = crate::legacy_convert::CatalogSessionView {
            snapshot: SessionSnapshot::new(vec![
                Message::user("start work"),
                Message::user_interruption(),
            ]),
            meta: SessionMeta::new("cancel-boundary", "/project", 1),
            presentation: PresentationFile::default(),
        };

        let displayed = merge_catalog_session_messages_for_display(
            &session,
            &TurnTimestamps::new(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(displayed.len(), 2);
        assert_eq!(
            displayed[1].internal_origin.as_deref(),
            Some(USER_INTERRUPTION_ORIGIN)
        );
        assert!(displayed[1].synthetic);
        assert!(displayed[1].content.is_empty());
    }

    /// The page groups models by account and names them as the settings do; a
    /// blank display name is no name.
    #[test]
    fn models_from_config_names_each_models_account() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "provider_accounts": {
                "gateway": { "provider": "openai", "display_name": "公司网关", "base_url": "https://llm.example.com/v1" },
                "deepseek": { "provider": "deepseek" }
            },
            "models": {
                "gw-glm": { "account": "gateway", "model": "glm-5", "display_name": "日常用" },
                "deepseek-v4-pro": { "account": "deepseek", "model": "deepseek-v4-pro", "display_name": " " }
            }
        }))
        .unwrap();
        let models = models_from_config(&config);
        let of = |id: &str| models.iter().find(|m| m.provider == id).unwrap();
        assert_eq!(of("gw-glm").account, "gateway");
        assert_eq!(of("gw-glm").account_label, "公司网关");
        assert_eq!(of("gw-glm").display_name.as_deref(), Some("日常用"));
        assert_eq!(
            of("deepseek-v4-pro").account_label,
            atomcode_config::provider_book::account_label(&config, "deepseek")
        );
        assert_eq!(of("deepseek-v4-pro").display_name, None);
    }

    /// With no settings file the page must learn that nothing is set up, which
    /// a 500 could not say.
    #[tokio::test]
    async fn no_settings_file_is_an_empty_model_list() {
        let _home = atomcode_home_test_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("ATOMCODE_HOME");
        std::env::set_var("ATOMCODE_HOME", home.path());
        let empty = get_models().await.into_response();
        std::fs::write(Config::default_path(), "models = 3\n").unwrap();
        let broken = get_models().await.into_response();
        match previous {
            Some(value) => std::env::set_var("ATOMCODE_HOME", value),
            None => std::env::remove_var("ATOMCODE_HOME"),
        }
        assert_eq!(empty.status(), StatusCode::OK);
        let body = axum::body::to_bytes(empty.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"[]");
        assert_eq!(broken.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn models_from_config_shows_effort_for_any_model_that_advertises_levels() {
        // A CodingPlan model whose server-advertised `reasoning_effort_levels` is
        // non-empty (e.g. qwen3.8-27b) must be effort_applicable in the webui — driven
        // by config, not a hardcoded `deepseek-v4-flash` name. A level-less model stays off.
        let config: Config = serde_json::from_value(serde_json::json!({
            "provider_accounts": {
                "AtomGit": { "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1" }
            },
            "models": {
                "AtomGit-qwen3.8-27b": {
                    "account": "AtomGit", "model": "qwen3.8-27b",
                    "reasoning_effort_levels": ["low", "medium", "xhigh"]
                },
                "AtomGit-GLM-5.2": { "account": "AtomGit", "model": "GLM-5.2" },
                "custom-auto": { "account": "AtomGit", "model": "custom-auto", "reasoning_effort": "auto" },
                "custom-fixed": { "account": "AtomGit", "model": "custom-fixed", "reasoning_effort": "high" }
            }
        }))
        .unwrap();

        let models = models_from_config(&config);
        let qwen = models
            .iter()
            .find(|m| m.model == "qwen3.8-27b")
            .expect("qwen model listed");
        assert!(
            qwen.effort_applicable,
            "a model advertising effort levels must show the selector"
        );
        assert_eq!(qwen.effort_levels, vec!["low", "medium", "xhigh"]);

        let glm = models
            .iter()
            .find(|m| m.model == "GLM-5.2")
            .expect("glm model listed");
        assert!(
            !glm.effort_applicable,
            "a model with no effort levels must not show the selector"
        );
        for model in ["custom-auto", "custom-fixed"] {
            let row = models.iter().find(|m| m.model == model).unwrap();
            assert!(!row.effort_applicable);
            assert!(row.effort_levels.is_empty());
        }
        assert_eq!(
            models
                .iter()
                .find(|m| m.model == "custom-fixed")
                .unwrap()
                .reasoning_effort
                .as_deref(),
            Some("high")
        );
    }

    #[test]
    fn chat_resolves_new_schema_model_selection() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "default_model": "AtomGit-deepseek-v4-flash",
            "provider_accounts": {
                "AtomGit": {
                    "provider": "openai",
                    "base_url": "https://llm-api.atomgit.com/v1"
                }
            },
            "models": {
                "AtomGit-deepseek-v4-flash": {
                    "account": "AtomGit",
                    "model": "deepseek-v4-flash",
                    "context_window": 128000
                }
            }
        }))
        .unwrap();

        let (selection, provider) =
            resolve_chat_provider(&config, Some("AtomGit-deepseek-v4-flash".into())).unwrap();
        assert_eq!(selection, "AtomGit-deepseek-v4-flash");
        assert_eq!(provider.model, "deepseek-v4-flash");
        assert_eq!(provider.provider_type, "openai");
    }

    #[test]
    fn chat_defaults_to_effective_model_selection() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "default_provider": "stale-legacy-default",
            "default_model": "AtomGit-GLM-5.2",
            "provider_accounts": {
                "AtomGit": {
                    "provider": "openai",
                    "base_url": "https://llm-api.atomgit.com/v1"
                }
            },
            "models": {
                "AtomGit-GLM-5.2": {
                    "account": "AtomGit",
                    "model": "GLM-5.2",
                    "context_window": 128000
                }
            }
        }))
        .unwrap();

        let (selection, provider) = resolve_chat_provider(&config, None).unwrap();
        assert_eq!(selection, "AtomGit-GLM-5.2");
        assert_eq!(provider.model, "GLM-5.2");
    }

    #[test]
    fn chat_still_resolves_legacy_provider() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "default_provider": "claude",
            "providers": {
                "claude": {
                    "type": "claude",
                    "model": "claude-opus-4-7"
                }
            }
        }))
        .unwrap();

        let (selection, provider) = resolve_chat_provider(&config, None).unwrap();
        assert_eq!(selection, "claude");
        assert_eq!(provider.model, "claude-opus-4-7");
        assert_eq!(provider.provider_type, "claude");
    }

    #[test]
    fn chat_rejects_unknown_selection() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "default_provider": "claude",
            "providers": {
                "claude": {
                    "type": "claude",
                    "model": "claude-opus-4-7"
                }
            }
        }))
        .unwrap();

        let error = resolve_chat_provider(&config, Some("missing".into())).unwrap_err();
        assert_eq!(error.to_string(), "Provider 'missing' not found");
    }

    #[test]
    fn models_endpoint_lists_new_schema_and_folded_codingplan_models() {
        // Selectable models living ONLY in the new schema (models/provider_accounts),
        // NOT in [providers.*] — the `/models` endpoint used to iterate only
        // `config.providers` and silently dropped these from the webui picker.
        let config: Config = serde_json::from_value(serde_json::json!({
            "default_model": "AtomGit-GLM-5.2",
            "provider_accounts": { "AtomGit": { "provider": "openai", "base_url": "https://llm-api.atomgit.com/v1" } },
            "models": {
                "AtomGit-GLM-5.2": { "account": "AtomGit", "model": "GLM-5.2", "context_window": 128000 },
                "AtomGit-Qwen": { "account": "AtomGit", "model": "Qwen", "context_window": 128000 }
            }
        }))
        .unwrap();

        let models = models_from_config(&config);
        let ids: Vec<&str> = models.iter().map(|m| m.provider.as_str()).collect();
        assert!(
            ids.contains(&"AtomGit-GLM-5.2"),
            "new-schema model listed: {ids:?}"
        );
        assert!(ids.contains(&"AtomGit-Qwen"), "{ids:?}");
        let glm = models
            .iter()
            .find(|m| m.provider == "AtomGit-GLM-5.2")
            .unwrap();
        assert!(glm.is_default, "effective selection is the default");
        assert_eq!(glm.model, "GLM-5.2");
    }

    #[test]
    fn startup_sync_only_runs_for_a_signed_in_online_process() {
        assert!(startup_sync_wanted(true, false));
        assert!(!startup_sync_wanted(false, false), "signed out");
        assert!(!startup_sync_wanted(true, true), "offline");
    }

    #[test]
    fn a_signed_out_startup_sync_leaves_config_and_marker_alone() {
        let temp = tempfile::tempdir().unwrap();
        use atomcode_codingplan::refresh::{sync_catalog, Schedule};
        let user_dir = temp.path();
        let path = user_dir.join("config.toml");
        let before = "# user settings\ndefault_provider = \"mine\"\n";
        std::fs::write(&path, before).unwrap();
        assert!(sync_catalog(&path, user_dir, Schedule::Startup)
            .unwrap()
            .is_none());
        assert_eq!(std::fs::read_to_string(path).unwrap(), before);
        assert!(atomcode_codingplan::read_last_sync(user_dir).is_none());
    }

    #[test]
    fn model_cards_use_verified_wire_ids_and_keep_configured_capabilities() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "providers": {
                "configured": { "type": "openai", "model": "GLM-5.3-Flash", "context_window": 12345, "supports_vision": false },
                "floating": { "type": "openai", "model": "deepseek-flash" },
                "unlisted": { "type": "openai", "model": "lumen-alpha" }
            }
        })).unwrap();
        let models = models_from_config(&config);
        let known = models
            .iter()
            .find(|model| model.provider == "configured")
            .unwrap();
        assert_eq!(known.model_card_id.as_deref(), Some("glm-5-3-flash"));
        assert_eq!(known.context_window, 12345);
        assert_eq!(known.model_card_status, "available");
        let unlisted = models
            .iter()
            .find(|model| model.provider == "unlisted")
            .unwrap();
        assert_eq!(unlisted.model_card_status, "no_public_data");
        assert!(unlisted.model_card_id.is_none());
        assert_eq!(known.supports_vision, Some(false));
        assert!(models
            .iter()
            .find(|model| model.provider == "floating")
            .unwrap()
            .model_card_id
            .is_none());
        assert_eq!(
            atomcode_capabilities::model_cards::catalog()["models"]
                .as_object()
                .unwrap()
                .len(),
            12
        );
    }

    #[test]
    fn models_endpoint_still_lists_legacy_providers() {
        // No models lost: a pure old-schema config ([providers.*]) is unchanged.
        let config: Config = serde_json::from_value(serde_json::json!({
            "default_provider": "claude",
            "providers": {
                "claude": { "type": "claude", "model": "claude-opus-4-7" },
                "glm": { "type": "openai", "model": "z-ai/glm-5" }
            }
        }))
        .unwrap();

        let models = models_from_config(&config);
        let ids: Vec<&str> = models.iter().map(|m| m.provider.as_str()).collect();
        assert!(ids.contains(&"claude") && ids.contains(&"glm"), "{ids:?}");
        assert!(
            models
                .iter()
                .find(|m| m.provider == "claude")
                .unwrap()
                .is_default,
            "default_provider maps to the default selection"
        );
    }

    #[test]
    fn delete_session_errors_preserve_storage_semantics() {
        assert!(valid_project_bucket("0123456789abcdef"));
        assert!(!valid_project_bucket("../outside"));

        let active = anyhow::Error::new(SessionStoreError::SessionInUse {
            id: "active".to_string(),
            path: PathBuf::from("active.lease"),
        });
        let (status, Json(body)) = classify_delete_session_error(&active);
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body.code.as_deref(), Some("SESSION_IN_USE"));
        assert!(!body.error.contains("active.lease"));
        // A lease is not only an active turn: it names where else it may be open.
        assert!(body.error.contains("another atomcode process"));

        let missing = anyhow::Error::new(SessionStoreError::NotFound {
            path: PathBuf::from("missing.meta"),
        });
        let (status, Json(body)) = classify_delete_session_error(&missing);
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body.code.as_deref(), Some("SESSION_NOT_FOUND"));
        assert!(!body.error.contains("missing.meta"));

        let invalid = anyhow::Error::new(SessionStoreError::InvalidId {
            id: "../outside".to_string(),
            reason: "path separators are forbidden",
        });
        let (status, Json(body)) = classify_delete_session_error(&invalid);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body.code.as_deref(), Some("INVALID_SESSION"));
        assert!(!body.error.contains("../outside"));

        let unexpected = anyhow::anyhow!("unexpected storage failure");
        let (status, Json(body)) = classify_delete_session_error(&unexpected);
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body.code.as_deref(), Some("DELETE_FAILED"));
        assert!(!body.error.contains("unexpected storage failure"));
    }

    #[test]
    fn session_repair_dry_run_does_not_write_and_apply_restores_strict_load() {
        use atomcode_capabilities::session::{PresentationFile, SessionMeta, StorageOwner};
        use atomcode_kernel::message::{Message, SessionSnapshot};

        let dir = tempfile::tempdir().unwrap();
        let manager = NativeSessionManager::with_root(dir.path());
        let lease = manager.acquire_lease("s1").unwrap();
        let snapshot = SessionSnapshot::new(vec![Message::user("recover me")]);
        let mut meta = SessionMeta::new("s1", "/project", 1);
        meta.owner = StorageOwner::Native;
        manager
            .commit_native_import(
                &lease,
                Some(&snapshot),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();
        assert!(matches!(
            repair_session_with_manager(&manager, "s1", false),
            Err(SessionStoreError::SessionInUse { .. })
        ));
        drop(lease);
        std::fs::remove_file(manager.presentation_path("s1").unwrap()).unwrap();

        let inspected = repair_session_with_manager(&manager, "s1", false).unwrap();
        assert_eq!(inspected.status, "repairable_missing_presentation");
        assert!(!inspected.applied);
        assert_eq!(inspected.metadata, "valid");
        assert_eq!(inspected.snapshot, "valid");
        assert_eq!(inspected.presentation, "missing");
        assert_eq!(inspected.message_count, Some(1));
        assert_eq!(inspected.transcript, "missing");
        assert!(!manager.presentation_path("s1").unwrap().exists());

        let repaired = repair_session_with_manager(&manager, "s1", true).unwrap();
        assert_eq!(repaired.status, "repaired");
        assert!(repaired.applied);
        assert_eq!(
            manager.load_native_session("s1").unwrap().snapshot,
            snapshot
        );
    }

    #[tokio::test]
    async fn corrupt_session_repair_error_is_non_destructive_and_redacted() {
        let error = SessionStoreError::Corrupt {
            kind: "presentation",
            message: "private corrupt bytes".into(),
        };
        let response = classify_repair_session_error(&error, "missing");
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], "not_repairable");
        assert_eq!(body["metadata"], "valid");
        assert_eq!(body["snapshot"], "valid");
        assert_eq!(body["presentation"], "corrupt");
        assert_eq!(body["transcript"], "missing");
        assert!(!String::from_utf8_lossy(&bytes).contains("private corrupt bytes"));
    }

    #[tokio::test]
    async fn missing_snapshot_is_not_misreported_as_a_missing_session() {
        let response = classify_repair_session_error(
            &SessionStoreError::NotFound {
                path: PathBuf::from("existing.snapshot"),
            },
            "present",
        );
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], "not_repairable");
        assert_eq!(body["metadata"], "valid");
        assert_eq!(body["snapshot"], "missing");
        assert_eq!(body["presentation"], "unchecked");
        assert_eq!(body["transcript"], "present");
    }

    #[tokio::test]
    async fn real_metadata_error_kinds_are_structured_as_not_repairable() {
        let cases = [
            (
                SessionStoreError::Corrupt {
                    kind: "session meta",
                    message: "bad json".into(),
                },
                "corrupt",
            ),
            (
                SessionStoreError::FutureSchema {
                    kind: "session meta",
                    found: 9,
                    supported: 1,
                },
                "future_schema",
            ),
            (
                SessionStoreError::TooLarge {
                    kind: "session meta",
                    limit: 10,
                    actual: 11,
                },
                "too_large",
            ),
        ];

        for (error, expected_state) in cases {
            let response = classify_repair_session_error(&error, "missing");
            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["status"], "not_repairable");
            assert_eq!(body["metadata"], expected_state);
            assert_eq!(body["snapshot"], "unchecked");
            assert_eq!(body["presentation"], "unchecked");
        }
    }

    #[test]
    fn todo_sources_view_pins_the_committed_batch_and_preserves_original_text() {
        use atomcode_kernel::session::{LoggedEvent, SessionEvent, SessionHeader};
        let _home = ScopedChatHome::new();
        let project = tempfile::tempdir().unwrap();
        let dirs = atomcode_coding::config::product_dirs_from_env();
        let manager = NativeSessionManager::for_project(project.path(), &dirs);
        let hash = NativeSessionManager::project_hash(project.path(), &dirs);
        let id = "todo-source-test";
        let lease = manager.acquire_lease(id).unwrap();
        let header = SessionHeader::new(id);
        let mut meta = atomcode_capabilities::session::SessionMeta::new(
            id,
            project.path().to_string_lossy(),
            0,
        );
        meta.owner = atomcode_capabilities::session::StorageOwner::Native;
        manager
            .create_event_session(&lease, &header, &meta)
            .unwrap();
        let original = "原始指导\r\n```diff\r\n@@ -1 +1 @@\r\n-old\r\n+new\r\n```";
        let event = |seq, event| LoggedEvent {
            seq,
            at: seq,
            event,
        };
        manager.append_events(&lease, &[
            event(1, SessionEvent::UserMessage { turn: 1, text: original.into(), images: vec![] }),
            event(2, SessionEvent::AssistantMessage { turn: 1, round: 1, text: String::new(), tool_calls: vec![atomcode_kernel::tool::ToolCall { id: "plan".into(), name: "todowrite".into(), arguments: serde_json::json!({"todos":[{"content":"apply fix","status":"in_progress"}],"source_seqs":[1]}).to_string() }], reasoning: String::new(), reasoning_blocks: vec![], meta: None }),
            event(3, SessionEvent::ToolResultLogged { turn:1, round:1, call_id:"plan".into(), content:"ok".into(), is_error:false, images:vec![] }),
        ]).unwrap();
        let list = todo_sources_view(&hash, id, TodoSourcesQuery::default()).unwrap();
        assert_eq!(list["sources"][0]["seq"], 1);
        let query = |batch_seq| TodoSourcesQuery {
            source_seq: Some(1),
            batch_seq: Some(batch_seq),
            batch_index: Some(0),
            offset: Some(0),
            limit: Some(16384),
        };
        let page = todo_sources_view(&hash, id, query(2)).unwrap();
        assert_eq!(page["page"]["text"], original);
        assert_eq!(
            todo_sources_view(&hash, id, query(99)).unwrap_err().0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            todo_sources_view("../../escape", id, TodoSourcesQuery::default())
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            todo_sources_view(&hash, "../other", TodoSourcesQuery::default())
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        manager
            .append_events(
                &lease,
                &[
                    event(
                        4,
                        SessionEvent::AssistantMessage {
                            turn: 2,
                            round: 1,
                            text: String::new(),
                            tool_calls: vec![atomcode_kernel::tool::ToolCall {
                                id: "clear".into(),
                                name: "todowrite".into(),
                                arguments: r#"{"todos":[]}"#.into(),
                            }],
                            reasoning: String::new(),
                            reasoning_blocks: vec![],
                            meta: None,
                        },
                    ),
                    event(
                        5,
                        SessionEvent::ToolResultLogged {
                            turn: 2,
                            round: 1,
                            call_id: "clear".into(),
                            content: "ok".into(),
                            is_error: false,
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();
        assert_eq!(
            todo_sources_view(&hash, id, query(2)).unwrap_err().0,
            StatusCode::CONFLICT
        );
        assert!(
            todo_sources_view(&hash, id, TodoSourcesQuery::default()).unwrap()["sources"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            manager.load_events(id).unwrap().len(),
            5,
            "source reads append no facts"
        );
    }

    /// A fork carries `parent` (its origin) and is still a normal session. The
    /// member check must key on `member`/`label`: keying on `parent` refused
    /// every forked session with 403 "member sessions are not independently
    /// readable", so its webui todo panel showed that error instead of sources.
    #[test]
    fn todo_sources_view_reads_a_forked_session_and_refuses_a_member() {
        use atomcode_kernel::session::{MemberHeader, SessionHeader};
        let _home = ScopedChatHome::new();
        let project = tempfile::tempdir().unwrap();
        let dirs = atomcode_coding::config::product_dirs_from_env();
        let manager = NativeSessionManager::for_project(project.path(), &dirs);
        let hash = NativeSessionManager::project_hash(project.path(), &dirs);
        let create = |id: &str, header: &SessionHeader| {
            let lease = manager.acquire_lease(id).unwrap();
            let mut meta = atomcode_capabilities::session::SessionMeta::new(
                id,
                project.path().to_string_lossy(),
                0,
            );
            meta.owner = atomcode_capabilities::session::StorageOwner::Native;
            manager.create_event_session(&lease, header, &meta).unwrap();
            lease
        };

        let mut fork = SessionHeader::new("forked-session");
        fork.parent = Some("lead-session".into());
        fork.inherited = 1;
        let _fork_lease = create("forked-session", &fork);
        assert!(
            todo_sources_view(&hash, "forked-session", TodoSourcesQuery::default()).is_ok(),
            "a forked session is not a member session"
        );

        let mut member = SessionHeader::new("member-session");
        member.parent = Some("lead-session".into());
        member.member = Some(MemberHeader {
            name: "scout".into(),
            role: "explorer".into(),
            task: "look around".into(),
            ..Default::default()
        });
        let _member_lease = create("member-session", &member);
        assert_eq!(
            todo_sources_view(&hash, "member-session", TodoSourcesQuery::default())
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );

        let mut child = SessionHeader::new("child-session");
        child.parent = Some("lead-session".into());
        child.label = Some("delegated task".into());
        let _child_lease = create("child-session", &child);
        assert_eq!(
            todo_sources_view(&hash, "child-session", TodoSourcesQuery::default())
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn context_summary_projection_reads_committed_history_without_counting_cleanup_or_replay() {
        let _home = ScopedChatHome::new();
        let project = tempfile::tempdir().unwrap();
        let dirs = atomcode_coding::config::product_dirs_from_env();
        let manager = NativeSessionManager::for_project(project.path(), &dirs);
        let lease = manager.acquire_lease("summary-test").unwrap();
        let header = atomcode_kernel::session::SessionHeader::new("summary-test");
        let mut meta = atomcode_capabilities::session::SessionMeta::new(
            "summary-test",
            project.path().to_string_lossy(),
            0,
        );
        meta.owner = atomcode_capabilities::session::StorageOwner::Native;
        manager
            .create_event_session(&lease, &header, &meta)
            .unwrap();
        let mut projector = ChatRuntimeProjector {
            summary_location: Some((project.path().into(), "summary-test".into())),
            summary_count: Some(0),
            ..Default::default()
        };
        use atomcode_kernel::session::{LoggedEvent, SessionEvent};
        manager
            .append_events(
                &lease,
                &[
                    LoggedEvent {
                        seq: 1,
                        at: 1,
                        event: SessionEvent::TurnStart { turn: 1 },
                    },
                    LoggedEvent {
                        seq: 2,
                        at: 2,
                        event: SessionEvent::Compacted {
                            turn: 1,
                            through: 1,
                            from: 0,
                            summary: "decisions".into(),
                        },
                    },
                ],
            )
            .unwrap();
        let finished = || CodingRuntimeEvent::CompactionFinished {
            completion: atomcode_coding::runtime::CompactionCompletion::Completed(
                atomcode_coding::runtime::CompactionOutcome::from_kernel(
                    atomcode_kernel::message::CompactTrigger::Auto { utilization: 0.9 },
                    1,
                    1,
                    100,
                    50,
                    true,
                    Some(100),
                ),
            ),
        };
        let first = projector.project_runtime(finished(), "summary-test");
        assert!(matches!(
            first.as_slice(),
            [ChatEvent::ContextSummary {
                count: 1,
                record: true
            }]
        ));
        assert!(matches!(
            projector
                .project_runtime(finished(), "summary-test")
                .as_slice(),
            [ChatEvent::ContextCompacting { active: false }]
        ));
        manager
            .append_events(
                &lease,
                &[LoggedEvent {
                    seq: 3,
                    at: 3,
                    event: SessionEvent::MessagesRewritten {
                        turn: 1,
                        texts: vec![],
                    },
                }],
            )
            .unwrap();
        assert!(matches!(
            projector
                .project_runtime(finished(), "summary-test")
                .as_slice(),
            [ChatEvent::ContextCompacting { active: false }]
        ));
        assert_eq!(
            context_summary_count(project.path(), "summary-test"),
            Some(1)
        );
        let changed_cwd = tempfile::tempdir().unwrap();
        assert_eq!(
            context_summary_count(changed_cwd.path(), "summary-test"),
            Some(1)
        );
        // A duplicate ID in the new cwd must not take over the original
        // session's counter, even though it is a directly readable event log.
        let duplicate_manager = NativeSessionManager::for_project(changed_cwd.path(), &dirs);
        let duplicate_lease = duplicate_manager.acquire_lease("summary-test").unwrap();
        let mut duplicate_meta = atomcode_capabilities::session::SessionMeta::new(
            "summary-test",
            changed_cwd.path().to_string_lossy(),
            0,
        );
        duplicate_meta.owner = atomcode_capabilities::session::StorageOwner::Native;
        duplicate_manager
            .create_event_session(&duplicate_lease, &header, &duplicate_meta)
            .unwrap();
        assert_eq!(
            context_summary_count(changed_cwd.path(), "summary-test"),
            None
        );
        assert_eq!(context_summary_count(project.path(), "summary-test"), None);
        assert_eq!(context_summary_count(project.path(), "missing"), None);
        let restored = NativeSessionManager::for_project(project.path(), &dirs)
            .load_events("summary-test")
            .unwrap();
        assert_eq!(
            atomcode_kernel::session::context_summary_count(&restored),
            1
        );
    }

    struct ScopedChatHome {
        _lock: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
        _dir: tempfile::TempDir,
    }

    impl ScopedChatHome {
        fn new() -> Self {
            let lock = atomcode_home_test_lock()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let previous = std::env::var_os("ATOMCODE_HOME");
            let dir = tempfile::tempdir().expect("chat test home");
            std::env::set_var("ATOMCODE_HOME", dir.path());
            Self {
                _lock: lock,
                previous,
                _dir: dir,
            }
        }
    }

    impl Drop for ScopedChatHome {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var("ATOMCODE_HOME", value),
                None => std::env::remove_var("ATOMCODE_HOME"),
            }
        }
    }

    fn chat_test_telemetry(home: &ScopedChatHome) -> Arc<Telemetry> {
        Telemetry::init(
            atomcode_telemetry::ResolvedConfig {
                state: TelemetryState::Disabled("test"),
                endpoint: String::new(),
                atomcode_dir: home._dir.path().to_path_buf(),
            },
            "test".into(),
        )
    }

    /// A page has no startup screen to read: what the file asked for and did not
    /// get travels with the config, and to the terminal the server started from.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn ignored_settings_reach_the_page_and_the_terminal() {
        use axum::response::IntoResponse;
        let _home = ScopedChatHome::new();
        let read = || async {
            let response = api_config::get_config().await.into_response();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            (
                status,
                body,
                config_startup_notice(api_config::load_config_with_warnings()),
            )
        };

        let (status, body, notice) = read().await;
        assert_eq!(status, StatusCode::OK, "no file yet is a fresh install");
        assert_eq!(body["config_warnings"], serde_json::json!([]));
        assert_eq!(notice, None);

        let path = Config::default_path();
        std::fs::write(
            &path,
            "[lsp.servers.rs]\ncommand = \"rust-analyzer\"\nretry_atempts = 31337\n\
             [providers.broken]\napi_key = \"fixture-secret\"\n",
        )
        .unwrap();
        let (status, body, notice) = read().await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["providers"].is_array(), "beside the config: {body}");
        let warnings = body["config_warnings"].to_string();
        let notice = notice.unwrap();
        for told in ["retry_atempts", "retry_attempts", "[providers.broken]"] {
            assert!(warnings.contains(told), "{told}: {warnings}");
            assert!(notice.contains(told), "{told}: {notice}");
        }
        for private in ["31337", "fixture-secret"] {
            assert!(!body.to_string().contains(private), "{body}");
            assert!(!notice.contains(private), "{notice}");
        }

        std::fs::write(&path, "[lsp]\nenabled = \"sometimes\"\n").unwrap();
        let (status, body, notice) = read().await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["error"].as_str(), notice.as_deref());
        assert!(notice.is_some_and(|notice| notice.contains("config.toml")));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_stale_provider_editor_cannot_redirect_another_tabs_saved_credentials() {
        use serde_json::json;
        use tower::ServiceExt;

        let _home = ScopedChatHome::new();
        let path = atomcode_config::config::Config::default_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"[provider_accounts.mine]
provider = "openai-compatible"
base_url = "https://a.example/v1"
api_key = "fixture-a"
"#,
        )
        .unwrap();
        let app = Router::new().route(
            "/provider-accounts/:account",
            axum::routing::patch(api_provider_accounts::edit_account),
        );
        let patch = |body: serde_json::Value| {
            app.clone().oneshot(
                axum::http::Request::patch("/provider-accounts/mine")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap(),
            )
        };
        let expected = json!({
            "provider":"openai-compatible", "base_url":"https://a.example/v1", "has_api_key":true
        });
        let saved = patch(json!({
            "expected_connection":expected, "base_url":"https://b.example/v1",
            "api_key":"fixture-b", "headers":{"x-private":"fixture-header-b"}
        }))
        .await
        .unwrap();
        assert_eq!(saved.status(), StatusCode::OK);
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("https://b.example/v1") && after.contains("fixture-b"));
        assert!(after.contains("fixture-header-b"));
        let stale = patch(json!({
            "expected_connection":expected, "base_url":"https://a.example/v1",
            "headers":{"x-private":null}
        }))
        .await
        .unwrap();
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(stale.into_body(), 4096).await.unwrap();
        let refusal = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap();
        assert_eq!(refusal["code"], "connection_changed");
        let unbound = patch(json!({"base_url":"https://a.example/v1"}))
            .await
            .unwrap();
        assert_eq!(unbound.status(), StatusCode::CONFLICT);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
        // A legacy rename still leaves the connection alone.
        let legacy = patch(json!({"display_name":"Renamed"})).await.unwrap();
        assert_eq!(legacy.status(), StatusCode::OK);
        let config = api_config::load_config().unwrap();
        let account = &config.provider_accounts["mine"];
        assert_eq!(account.base_url.as_deref(), Some("https://b.example/v1"));
        assert_eq!(account.api_key.as_deref(), Some("fixture-b"));
    }

    fn git_panel_router(state: AppState) -> Router {
        Router::new()
            .route("/sessions", post(create_session))
            .route("/git/status", get(git_ops::status))
            .route("/git/diff", get(git_ops::diff))
            .route("/git/init", post(git_ops::init))
            .route("/git/clone", post(git_ops::clone))
            .route("/git/stage", post(git_ops::stage))
            .route("/git/unstage", post(git_ops::unstage))
            .route("/git/commit", post(git_ops::commit))
            .route("/git/pull", post(git_ops::pull))
            .route("/git/push", post(git_ops::push))
            .with_state(state)
    }

    async fn git_panel_call(
        app: &Router,
        uri: &str,
        body: serde_json::Value,
        expected: StatusCode,
    ) -> serde_json::Value {
        use tower::ServiceExt;
        let request = if body.is_null() {
            axum::http::Request::get(uri).body(axum::body::Body::empty())
        } else {
            axum::http::Request::post(uri)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
        }
        .unwrap();
        // Git is a real child process. Inhibit paused-clock auto-advance while
        // waiting for its I/O, or the command timeout can elapse before it runs.
        let app = app.clone();
        let response = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(app.oneshot(request))
        })
        .await
        .unwrap()
        .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        assert_eq!(
            status,
            expected,
            "{uri}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn git_panel_rejects_unbound_operations_and_never_falls_back_from_an_unknown_session() {
        use serde_json::json;

        let home = ScopedChatHome::new();
        let state = chat_test_state(&home);
        let previous = home._dir.path().join("previous");
        let current = home._dir.path().join("current");
        std::fs::create_dir(&previous).unwrap();
        std::fs::create_dir(&current).unwrap();
        state.project.write().await.working_dir = current.clone();
        let app = git_panel_router(state);
        for (uri, body) in [
            ("/git/status?session_id=missing-session", json!(null)),
            ("/git/diff?path=a&kind=worktree", json!(null)),
            ("/git/init", json!({})),
            ("/git/init", json!({"expected_working_dir": previous})),
            (
                "/git/clone",
                json!({"url": "local", "expected_working_dir": previous}),
            ),
            ("/git/stage", json!({"paths": ["a"]})),
            ("/git/unstage", json!({"paths": ["a"]})),
            ("/git/commit", json!({"message": "do not commit"})),
            ("/git/pull", json!({})),
            ("/git/push", json!({})),
            (
                "/git/push",
                json!({"session_id": "missing-session", "expected_root": current}),
            ),
        ] {
            let error = git_panel_call(&app, uri, body, StatusCode::CONFLICT).await;
            assert_eq!(error["code"], "git_target_changed", "{uri}");
            assert_eq!(error["retryable"], false, "{uri}");
        }
        assert!(std::fs::read_dir(current).unwrap().next().is_none());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn git_panel_switching_projects_cannot_redirect_a_commit_or_push() {
        use serde_json::json;
        let home = ScopedChatHome::new();
        let app = git_panel_router(chat_test_state(&home));
        // The root is echoed through JSON and a query string. A newline in
        // the path must not turn the first line into a different repository.
        let a = home._dir.path().join(if cfg!(unix) {
            "a\n & + one"
        } else {
            "a & + one"
        });
        let b = home._dir.path().join("b");
        for dir in [&a, &b] {
            std::fs::create_dir(dir).unwrap();
            let result = std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(dir)
                .status();
            match result {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                result => assert!(result.unwrap().success()),
            }
            std::fs::write(dir.join("shared.txt"), "local edit").unwrap();
        }
        let session = git_panel_call(
            &app,
            "/sessions",
            json!({"working_dir": a}),
            StatusCode::CREATED,
        )
        .await;
        let panel_a = git_panel_call(&app, "/git/status", json!(null), StatusCode::OK).await;
        let session_id = session["id"].as_str().unwrap();
        assert_eq!(panel_a["repo"], true);
        git_panel_call(
            &app,
            "/sessions",
            json!({"working_dir": b}),
            StatusCode::CREATED,
        )
        .await;
        let panel_b = git_panel_call(&app, "/git/status", json!(null), StatusCode::OK).await;
        assert_ne!(panel_a["root"], panel_b["root"]);
        git_panel_call(
            &app,
            "/git/stage",
            json!({"expected_root":panel_b["root"],"paths":["shared.txt"]}),
            StatusCode::OK,
        )
        .await;
        let before = git_panel_call(&app, "/git/status", json!(null), StatusCode::OK).await;
        assert_eq!(before["changes"][0]["staged"], true);
        assert_eq!(before["has_commits"], false);

        for (uri, body) in [
            (
                "/git/commit",
                json!({"expected_root":panel_a["root"],"message":"wrong repository"}),
            ),
            ("/git/push", json!({"expected_root":panel_a["root"]})),
            (
                "/git/unstage",
                json!({"expected_root":panel_a["root"],"paths":["shared.txt"]}),
            ),
            (
                "/git/commit",
                json!({"session_id":session_id,"expected_root":panel_b["root"],"message":"wrong session"}),
            ),
        ] {
            let error = git_panel_call(&app, uri, body, StatusCode::CONFLICT).await;
            assert_eq!(error["code"], "git_target_changed");
        }

        // A scoped tab can still read and stage in A, even after B became current.
        let scoped = format!("/git/status?session_id={session_id}");
        assert_eq!(
            git_panel_call(&app, &scoped, json!(null), StatusCode::OK).await,
            panel_a
        );
        git_panel_call(
            &app,
            "/git/stage",
            json!({"session_id":session_id,"expected_root":panel_a["root"],"paths":["shared.txt"]}),
            StatusCode::OK,
        )
        .await;
        let after = git_panel_call(&app, &scoped, json!(null), StatusCode::OK).await;
        assert_eq!(after["changes"][0]["staged"], true);
        let mut diff = reqwest::Url::parse("http://localhost/git/diff").unwrap();
        diff.query_pairs_mut()
            .append_pair("session_id", session_id)
            .append_pair("expected_root", panel_a["root"].as_str().unwrap())
            .append_pair("kind", "staged")
            .append_pair("path", "shared.txt");
        let uri = format!("/git/diff?{}", diff.query().unwrap());
        let staged = git_panel_call(&app, &uri, json!(null), StatusCode::OK).await;
        assert!(staged["patch"].as_str().unwrap().contains("+local edit"));
        assert_eq!(
            git_panel_call(&app, "/git/status", json!(null), StatusCode::OK).await,
            before
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn git_branch_endpoint_reads_display_metadata_without_changing_the_project() {
        use axum::response::IntoResponse;
        let home = ScopedChatHome::new();
        let state = chat_test_state(&home);
        let checkout = home._dir.path().join("checkout");
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        std::fs::write(
            checkout.join(".git/HEAD"),
            "ref: refs/heads/feature/web-branch\n",
        )
        .unwrap();
        let query = serde_json::from_value(serde_json::json!({ "dir": checkout })).unwrap();
        let response = git_branch::get(State(state.clone()), Query(query))
            .await
            .unwrap()
            .into_response();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(data["branch"], "feature/web-branch");
        assert_eq!(state.project.read().await.working_dir, home._dir.path());
        std::fs::create_dir_all(checkout.join(".jj/repo")).unwrap();
        let query = serde_json::from_value(serde_json::json!({ "dir": checkout })).unwrap();
        let response = git_branch::get(State(state.clone()), Query(query))
            .await
            .unwrap()
            .into_response();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(data["vcs"], "jj");
        assert_eq!(data["branch"], "feature/web-branch");
        assert!(data.get("label").is_none());

        let relative = serde_json::from_value(serde_json::json!({ "dir": "relative" })).unwrap();
        assert!(matches!(
            git_branch::get(State(state), Query(relative)).await,
            Err(StatusCode::BAD_REQUEST)
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn workspace_http_hides_groups_without_deleting_directories_and_can_restore_them() {
        use axum::routing::patch;
        use tower::ServiceExt;
        let home = ScopedChatHome::new();
        let state = chat_test_state(&home);
        let dir = state.project.read().await.working_dir.clone();
        std::fs::write(dir.join("keep-source.txt"), "keep").unwrap();
        let hash = hash_path(&dir);
        let app = axum::Router::new()
            .route("/projects", get(get_projects))
            .route("/projects/:hash", patch(patch_project).delete(hide_project))
            .with_state(state.clone());
        let request = |method: &str, path: &str, body: serde_json::Value| {
            axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("Content-Type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap()
        };
        let route = format!("/projects/{hash}");
        let pinned = app
            .clone()
            .oneshot(request("PATCH", &route, serde_json::json!({"pinned":true})))
            .await
            .unwrap();
        assert_eq!(pinned.status(), StatusCode::OK);
        let hidden = app
            .clone()
            .oneshot(request("DELETE", &route, serde_json::Value::Null))
            .await
            .unwrap();
        assert_eq!(hidden.status(), StatusCode::OK);
        let listed = app
            .clone()
            .oneshot(request("GET", "/projects", serde_json::Value::Null))
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(listed.into_body(), 65536)
            .await
            .unwrap();
        let projects: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let group = projects
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["hash"] == hash)
            .unwrap();
        assert_eq!(group["hidden"], true);
        assert_eq!(group["pinned"], true);
        assert_eq!(group["session_count"], 0);
        let restored = app
            .clone()
            .oneshot(request(
                "PATCH",
                &route,
                serde_json::json!({"hidden":false}),
            ))
            .await
            .unwrap();
        assert_eq!(restored.status(), StatusCode::OK);
        let pref =
            &project_preferences::read(atomcode_coding::config::product_dirs_from_env().user())
                .unwrap()[&hash];
        assert!(!pref.hidden && pref.pinned);
        assert_eq!(
            std::fs::read_to_string(dir.join("keep-source.txt")).unwrap(),
            "keep"
        );
        assert_eq!(state.project.read().await.working_dir, dir);
        let invalid = app
            .clone()
            .oneshot(request(
                "DELETE",
                "/projects/invalid",
                serde_json::Value::Null,
            ))
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        let unknown = app
            .oneshot(request(
                "PATCH",
                "/projects/ffffffffffffffff",
                serde_json::json!({"hidden":true}),
            ))
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn live_message_accepts_large_image_bodies_up_to_the_chat_limit() {
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let app = chat_message_routes()
            .layer(axum::Extension(SessionMode::Webui))
            .with_state(chat_test_state(&home));
        // Omit the required message so an admitted body fails at JSON validation,
        // without creating a session or calling a model.
        let prefix = r#"{"images":[{"media_type":"image/png","data":""#;
        let suffix = r#""}]}"#;
        for (size, expected) in [
            (2_365_600, StatusCode::UNPROCESSABLE_ENTITY),
            (
                CHAT_REQUEST_BODY_LIMIT_BYTES,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                CHAT_REQUEST_BODY_LIMIT_BYTES + 1,
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
        ] {
            let mut body = Vec::with_capacity(size);
            body.extend_from_slice(prefix.as_bytes());
            body.resize(size - suffix.len(), b'A');
            body.extend_from_slice(suffix.as_bytes());
            let request = axum::http::Request::post("/live/message")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected, "request size: {size}");
        }
    }

    fn chat_test_state(home: &ScopedChatHome) -> AppState {
        let working_dir = home._dir.path().to_path_buf();
        let (shutdown_tx, _) = watch::channel(false);
        AppState {
            project: Arc::new(RwLock::new(ProjectState {
                working_dir: working_dir.clone(),
                previous_dir: None,
                recent_dirs: Vec::new(),
                name: "chat-test".into(),
            })),
            terminals: workbench::Terminals::default(),
            active_chats: ActiveChatRegistry::default(),
            compactions: Default::default(),
            login_sessions: Arc::new(RwLock::new(HashMap::new())),
            login_start_lock: Arc::new(Mutex::new(())),
            daemon_instance_id: Arc::from("chat-test-instance"),
            telemetry: chat_test_telemetry(home),
            repo_origin: detect_repo_origin(&working_dir),
            shutdown_tx,
            last_activity: Arc::new(std::sync::atomic::AtomicI64::new(now_unix_ms())),
            active_connections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            webui_tokens: auth_token::WebuiTokenStore::default(),
            enforce_token: false,
            app_user_id: String::new(),
            pending_permissions: permission_bridge::PermissionResponders::new(),
            pending_user_inputs: permission_bridge::UserInputResponders::new(),
            bind_host: "127.0.0.1".into(),
            bind_port: 13456,
            webui_cookie_name: auth_token::webui_cookie_name(13456),
            cue_providers: api_cue::CueProviders::default(),
        }
    }

    fn assert_browser_security_headers(response: &axum::response::Response) {
        let headers = response.headers();
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(
            headers[axum::http::HeaderName::from_static("permissions-policy")],
            "camera=(), microphone=(), geolocation=()"
        );
        let csp = headers[axum::http::HeaderName::from_static("content-security-policy")]
            .to_str()
            .unwrap();
        for directive in [
            "default-src 'self'",
            "script-src 'self'",
            "frame-ancestors 'none'",
            "object-src 'none'",
            "base-uri 'none'",
            "connect-src 'self'",
        ] {
            assert!(csp.contains(directive), "missing {directive}: {csp}");
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn the_public_router_carries_security_headers_on_handoff_and_fallbacks() {
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let mut state = chat_test_state(&home);
        state.enforce_token = true;
        state.webui_tokens.insert("good-token".into());
        let app = public_webui_router().with_state(state);

        let send = |uri: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(
                    axum::http::Request::builder()
                        .uri(uri)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
            }
        };

        // The one-time-token handoff is the most sensitive public response:
        // it carries the session cookie and must have the same policy.
        let response = send("/?token=good-token").await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(response.headers().contains_key(header::SET_COOKIE));
        assert_browser_security_headers(&response);

        // JSON 404 for an unknown API path still comes through the public
        // fallback and must not lose the headers.
        let response = send("/api/does-not-exist").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_browser_security_headers(&response);

        let response = send("/some/spa/route").await;
        if std::env::var("ATOMCODE_WEBUI_DEV").is_ok() {
            assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        } else if webui::is_built() {
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html");
        } else {
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
        assert_browser_security_headers(&response);

        let response = send("/?dsh-frame").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "SAMEORIGIN");
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        let csp = response.headers()
            [axum::http::HeaderName::from_static("content-security-policy")]
        .to_str()
        .unwrap();
        assert!(csp.contains("sandbox allow-scripts"));
        assert!(csp.contains("frame-ancestors 'self'"));
        assert!(csp.contains("default-src 'none'"));
        assert!(!csp.contains("allow-same-origin"));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn webui_index_handoff_shares_the_auth_failure_budget() {
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let mut state = chat_test_state(&home);
        state.enforce_token = true;
        state.webui_tokens.insert("good-token".into());
        let app = Router::new()
            .route("/", get(serve_webui_index))
            .with_state(state);

        let send = |token: &'static str| {
            let app = app.clone();
            async move {
                let response = app
                    .oneshot(
                        axum::http::Request::builder()
                            .uri(format!("/?token={token}"))
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let retry_after = response
                    .headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok());
                (response.status(), retry_after)
            }
        };

        // The valid handoff sets the cookie and clears the failure budget.
        assert_eq!(send("good-token").await.0, StatusCode::FOUND);
        for _ in 0..auth_token::AUTH_FAILURE_LIMIT - 1 {
            assert_ne!(send("wrong-token").await.0, StatusCode::TOO_MANY_REQUESTS);
        }
        let (status, retry_after) = send("wrong-token").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(
            matches!(retry_after, Some(1..=30)),
            "Retry-After must be seconds in 1..=30, got {retry_after:?}"
        );
        let (status, retry_after) = send("wrong-token").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(
            matches!(retry_after, Some(1..=30)),
            "blocked handoffs must carry Retry-After, got {retry_after:?}"
        );
        assert_eq!(
            send("good-token").await.0,
            StatusCode::FOUND,
            "the recovery handoff must still work during a block"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn webui_devices_preserve_owner_and_isolate_device_access() {
        use tower::ServiceExt;
        let home = ScopedChatHome::new();
        let mut state = chat_test_state(&home);
        state.enforce_token = true;
        let owner = "dev1_legacy-owner";
        state.webui_tokens.insert(owner.into());
        let app = Router::new()
            .route("/project", get(|| async { StatusCode::OK }))
            .route(
                "/tunnel/devices",
                get(webui_devices::list).post(webui_devices::enroll),
            )
            .route(
                "/tunnel/forget",
                axum::routing::delete(webui_devices::forget),
            )
            .route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_token::require_webui_token,
            ))
            .with_state(state);
        let send = |method: &str, path: &str, token: &str| {
            let request = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap();
            app.clone().oneshot(request)
        };
        let response = send("POST", "/tunnel/devices", owner).await.unwrap();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let grant: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let device = grant["token"].as_str().unwrap();
        for (method, path, token, status) in [
            ("GET", "/project", device, 200),
            ("POST", "/tunnel/devices", device, 403),
            ("GET", "/tunnel/devices", device, 403),
            ("DELETE", "/tunnel/forget", device, 204),
            ("GET", "/project", device, 401),
            ("GET", "/project", owner, 200),
        ] {
            assert_eq!(
                send(method, path, token).await.unwrap().status().as_u16(),
                status
            );
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn require_webui_token_returns_429_after_repeated_failures() {
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let mut state = chat_test_state(&home);
        state.enforce_token = true;
        state.webui_tokens.insert("good-token".into());
        let app = Router::new()
            .route("/ping", get(|| async { StatusCode::OK }))
            .route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_token::require_webui_token,
            ))
            .with_state(state);

        let send = |token: Option<&'static str>| {
            let app = app.clone();
            async move {
                let mut request = axum::http::Request::builder().method("GET").uri("/ping");
                if let Some(token) = token {
                    request = request.header("authorization", format!("Bearer {token}"));
                }
                let response = app
                    .oneshot(request.body(axum::body::Body::empty()).unwrap())
                    .await
                    .unwrap();
                let retry_after = response
                    .headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok());
                (response.status(), retry_after)
            }
        };

        // Missing credentials are not guesses and must not consume the budget.
        for _ in 0..auth_token::AUTH_FAILURE_LIMIT + 2 {
            assert_eq!(send(None).await.0, StatusCode::UNAUTHORIZED);
        }

        for _ in 0..auth_token::AUTH_FAILURE_LIMIT - 1 {
            assert_eq!(send(Some("wrong-token")).await.0, StatusCode::UNAUTHORIZED);
        }
        let (status, retry_after) = send(Some("wrong-token")).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(
            matches!(retry_after, Some(1..=30)),
            "Retry-After must be seconds in 1..=30, got {retry_after:?}"
        );
        let (status, retry_after) = send(Some("wrong-token")).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(
            matches!(retry_after, Some(1..=30)),
            "blocked retries must carry Retry-After, got {retry_after:?}"
        );
        assert_eq!(
            send(Some("good-token")).await.0,
            StatusCode::OK,
            "a valid token must still work during a block; the block only stops guesses"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn chat_http_approval_decisions_require_one_exact_pending_identity() {
        use tower::ServiceExt;
        let home = ScopedChatHome::new();
        let mut state = chat_test_state(&home);
        state.enforce_token = true;
        state.webui_tokens.insert("approval-test-token".into());
        let routes = state.pending_permissions.clone();
        let (tx, mut rx) = mpsc::unbounded_channel();
        routes.register("session".into(), tx);
        let app = Router::new()
            .route("/chat/permission", post(chat_permission))
            .route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_token::require_webui_token,
            ))
            .with_state(state);
        let send = |body: serde_json::Value, authorized: bool| {
            let app = app.clone();
            async move {
                let mut req = axum::http::Request::builder()
                    .method("POST")
                    .uri("/chat/permission")
                    .header("content-type", "application/json");
                if authorized {
                    req = req.header("authorization", "Bearer approval-test-token");
                }
                let response = app
                    .oneshot(req.body(axum::body::Body::from(body.to_string())).unwrap())
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&bytes)
                        .unwrap_or(serde_json::Value::Null),
                )
            }
        };
        assert_eq!(
            send(
                serde_json::json!({"session_id":"session","decision":"allow"}),
                false
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        let mut previous = String::new();
        for decision in [
            "allow",
            "deny",
            "always_allow",
            "allow_all_bash",
            "allow_persist",
            "allow_project",
        ] {
            routes.pending_call("session", Some("reused-call"));
            let token = routes.approval_id("session", "reused-call").unwrap();
            for (call, approval) in [
                (Some("wrong"), Some(token.as_str())),
                (None, Some(token.as_str())),
                (Some("reused-call"), None),
                (Some("reused-call"), Some(previous.as_str())),
            ] {
                let (_, reply) = send(serde_json::json!({"session_id":"session","decision":decision,"call_id":call,"approval_id":approval}), true).await;
                assert_eq!(reply["success"], false, "{decision}: {reply}");
                assert!(rx.try_recv().is_err());
            }
            let body = serde_json::json!({"session_id":"session","decision":decision,"call_id":"reused-call","approval_id":token});
            assert_eq!(send(body.clone(), true).await.1["success"], true);
            let answer = rx.try_recv().unwrap();
            assert_eq!(answer.call_id.as_deref(), Some("reused-call"));
            assert_eq!(answer.approval_id.as_deref(), Some(token.as_str()));
            assert_eq!(answer.persist_mcp_tool, decision == "allow_persist");
            assert_eq!(answer.persist_project_rule, decision == "allow_project");
            assert_eq!(send(body, true).await.1["success"], false);
            assert!(rx.try_recv().is_err());
            previous = token;
        }
        routes.unregister("session");
        assert_eq!(send(serde_json::json!({"session_id":"session","decision":"allow","call_id":"reused-call","approval_id":previous}), true).await.1["success"], false);
    }

    #[tokio::test]
    async fn automation_http_requires_auth_and_preserves_revision_and_replay_semantics() {
        use tower::ServiceExt;
        let home = ScopedChatHome::new();
        let mut state = chat_test_state(&home);
        state.enforce_token = true;
        state.webui_tokens.insert("automation-test-token".into());
        let service = atomcode_schedule::service::Service::new(
            atomcode_schedule::Store::new(home._dir.path().join("schedules")),
            None,
        );
        let app = api_schedule::routes::<AppState>(state.project.clone(), service.clone())
            .route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_token::require_webui_token,
            ))
            .with_state(state);
        let request = |method: &str, path: &str, body: serde_json::Value, authorized: bool| {
            let mut builder = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json");
            if authorized {
                builder = builder.header("authorization", "Bearer automation-test-token");
            }
            builder
                .body(axum::body::Body::from(body.to_string()))
                .unwrap()
        };
        assert_eq!(
            app.clone()
                .oneshot(request(
                    "GET",
                    "/schedules/events",
                    serde_json::Value::Null,
                    false
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let unauthorized = app
            .clone()
            .oneshot(request("GET", "/schedules", serde_json::Value::Null, false))
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let task = serde_json::json!({"id":"http-task","title":"Review","prompt":"Review changes","cwd":home._dir.path(),"schedule":{"kind":"daily","time":"09:00"}});
        let create = serde_json::json!({"request_id":"create-http","action":"create","task":task});
        assert_eq!(
            app.clone()
                .oneshot(request("POST", "/schedules", create.clone(), false))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let other = tempfile::tempdir().unwrap();
        let mut outside = task.clone();
        outside["id"] = serde_json::json!("other-project");
        outside["cwd"] = serde_json::json!(other.path());
        let denied =
            serde_json::json!({"request_id":"outside-http","action":"create","task":outside});
        assert_eq!(
            app.clone()
                .oneshot(request("POST", "/schedules", denied, true))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert!(service.catalog().unwrap().is_empty());
        let response = app
            .clone()
            .oneshot(request("POST", "/schedules", create.clone(), true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let first: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let revision = first["entry"]["revision"].as_str().unwrap();
        assert_eq!(first["entry"]["registration"], "error");
        let replay = app
            .clone()
            .oneshot(request("POST", "/schedules", create.clone(), true))
            .await
            .unwrap();
        assert_eq!(replay.status(), StatusCode::OK);
        assert_eq!(service.catalog().unwrap().len(), 1);
        let conflict = serde_json::json!({"request_id":"conflict-http","action":"update","task":task,"expected":"outdated"});
        assert_eq!(
            app.clone()
                .oneshot(request("POST", "/schedules", conflict, true))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        let lease = service.store.begin("http-task").unwrap();
        lease.session("native-recorded-session").unwrap();
        lease
            .finish("error", Some("provider unavailable".into()))
            .unwrap();
        let response = app
            .clone()
            .oneshot(request(
                "GET",
                "/schedules/http-task/history",
                serde_json::Value::Null,
                true,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let events: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(events["events"].as_array().unwrap().len(), 3);
        assert_eq!(events["events"][1]["session_id"], "native-recorded-session");
        let remove = serde_json::json!({"request_id":"delete-http","action":"delete","id":"http-task","expected":revision});
        for _ in 0..2 {
            assert_eq!(
                app.clone()
                    .oneshot(request("POST", "/schedules", remove.clone(), true))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::OK
            );
        }
        // A late create acknowledgement must not recreate a task deleted later.
        assert_eq!(
            app.oneshot(request("POST", "/schedules", create, true))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(service.catalog().unwrap().is_empty());
        assert_eq!(service.store.history("http-task").unwrap().len(), 3);
    }

    #[test]
    fn new_chat_assignment_is_sent_only_after_the_native_aggregate_is_durable() {
        let home = ScopedChatHome::new();
        let working_dir = home._dir.path().join("project");
        std::fs::create_dir_all(&working_dir).unwrap();
        let session_id = "11111111-1111-4111-8111-111111111111";
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        publish_chat_session_assignment(&working_dir, session_id, true, &event_tx).unwrap();

        let manager = NativeSessionManager::for_project(
            &working_dir,
            &atomcode_coding::config::product_dirs_from_env(),
        );
        let loaded = manager.load_native_session(session_id).unwrap();
        assert!(loaded.snapshot.messages.is_empty());
        assert!(matches!(
            event_rx.try_recv(),
            Ok(ChatEvent::SessionAssigned { session_id: assigned }) if assigned == session_id
        ));
    }

    #[test]
    fn failed_new_chat_persistence_does_not_publish_a_session_id() {
        let home = ScopedChatHome::new();
        let working_dir = home._dir.path().join("project");
        std::fs::create_dir_all(&working_dir).unwrap();
        let sessions_root =
            NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env());
        std::fs::write(&sessions_root, b"block session directory creation").unwrap();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();

        let result = publish_chat_session_assignment(
            &working_dir,
            "22222222-2222-4222-8222-222222222222",
            true,
            &event_tx,
        );

        assert!(result.is_err());
        assert!(event_rx.try_recv().is_err());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn mcp_trust_follows_the_displayed_project_and_reports_reload_separately() {
        use atomcode_capabilities::mcp::trust::is_project_trusted;
        use atomcode_coding::{
            CodingRuntimeHandle, DriverCommand, RuntimePhase, RuntimeStatus, RuntimeUnavailable,
        };
        use tower::ServiceExt;

        // No runtime handle: a reload of the terminal's project will fail. A
        // reload attempted for a different project would fail this test too.
        struct Terminal;
        impl live_hub::LiveRuntimeControl for Terminal {
            fn status(&self) -> RuntimeStatus {
                RuntimeStatus {
                    generation: 1,
                    phase: RuntimePhase::Ready,
                }
            }
            fn dispatch(&self, _: DriverCommand) -> Result<(), RuntimeUnavailable> {
                panic!("trust should not dispatch a command")
            }
            fn handle(&self) -> Option<CodingRuntimeHandle> {
                None
            }
        }

        let home = ScopedChatHome::new();
        let mut state = chat_test_state(&home);
        state.enforce_token = true;
        let a = home._dir.path().join("terminal");
        let b = home._dir.path().join("web");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::fs::write(
            b.join(".mcp.json"),
            r#"{"mcpServers":{"web-only":{"command":"/bin/true"}}}"#,
        )
        .unwrap();
        let terminal = native_live::register_embedded_runtime(
            "terminal-session".into(),
            a.clone(),
            "test".into(),
            "test".into(),
            atomcode_kernel::message::SessionSnapshot::new(Vec::new()),
            Arc::new(Terminal),
        )
        .unwrap();
        state.project.write().await.working_dir = b.clone();
        let Json(status) = mcp_status(State(state.clone())).await;
        assert_eq!(status.working_dir.as_deref(), b.to_str());
        assert_eq!(status.blocked, ["web-only"]);

        let app = Router::new()
            .route("/live/mcp/trust", post(live_api::live_mcp_trust))
            .with_state(state.clone());
        let trust = |body: Option<serde_json::Value>| {
            let app = app.clone();
            async move {
                let request = axum::http::Request::post("/live/mcp/trust");
                let request = match body {
                    Some(body) => request
                        .header("Content-Type", "application/json")
                        .body(axum::body::Body::from(body.to_string())),
                    None => request.body(axum::body::Body::empty()),
                }
                .unwrap();
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                )
            }
        };
        let shown = serde_json::json!({"working_dir": status.working_dir});
        let dirs = atomcode_coding::config::product_dirs_from_env();
        state.project.write().await.working_dir = a.clone();
        for missing in [None, Some(serde_json::json!({}))] {
            let (code, result) = trust(missing).await;
            assert_eq!(code, StatusCode::BAD_REQUEST);
            assert_eq!(result["code"], "mcp_project_required");
            assert!(!is_project_trusted(&a, dirs.user()));
            assert!(!is_project_trusted(&b, dirs.user()));
        }
        let (code, result) = trust(Some(shown.clone())).await;
        assert_eq!(code, StatusCode::CONFLICT);
        assert_eq!(result["code"], "mcp_project_changed");
        assert!(!is_project_trusted(&a, dirs.user()));
        assert!(!is_project_trusted(&b, dirs.user()));
        state.project.write().await.working_dir = b.clone();
        let (code, result) = trust(Some(shown)).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(result, serde_json::json!({"ok":true,"trusted":true}));
        assert!(is_project_trusted(&b, dirs.user()));
        assert!(!is_project_trusted(&a, dirs.user()));
        assert!(mcp_status(State(state.clone())).await.0.blocked.is_empty());

        state.project.write().await.working_dir = a.clone();
        let (code, result) = trust(Some(serde_json::json!({"working_dir":a}))).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(result, serde_json::json!({"ok":false,"trusted":true}));
        assert!(is_project_trusted(&a, dirs.user()));
        native_live::unregister_embedded_runtime(&terminal).unwrap();
    }

    /// With no live session nothing is connected, and `/mcp/status` says so: the
    /// configured servers are listed `disconnected` (not `connecting`, which a front
    /// end polls on), and a server withheld by project trust stays out of the rows.
    /// It used to connect every server a second time, on a registry of its own,
    /// only to report on them.
    #[tokio::test(flavor = "current_thread")]
    async fn mcp_status_without_a_live_session_connects_nothing() {
        let home = ScopedChatHome::new();
        let state = chat_test_state(&home);
        let dir = state.project.read().await.working_dir.clone();
        std::fs::write(
            dir.join("mcp.json"),
            r#"{"mcpServers":{"user-srv":{"command":"/bin/true"}}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".mcp.json"),
            r#"{"mcpServers":{"project-srv":{"command":"/bin/true"}}}"#,
        )
        .unwrap();

        let Json(status) = mcp_status(State(state)).await;

        assert_eq!(status.source, "daemon");
        let rows: Vec<(&str, &str)> = status
            .servers
            .iter()
            .map(|row| (row.name.as_str(), row.status.as_str()))
            .collect();
        assert_eq!(rows, vec![("user-srv", "disconnected")]);
        assert!(status.servers.iter().all(|row| row.tool_count.is_none()));
        assert_eq!(status.blocked, vec!["project-srv".to_string()]);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn chat_waits_until_the_idle_menu_has_released_its_session() {
        let registry = ActiveChatRegistry::default();
        let menu = registry
            .reserve(Some("session"), None, ChatOwner::Menu)
            .await
            .unwrap();
        assert!(registry.active_session_ids().await.is_empty());
        let replacement = registry.admit(Some("session"), Some("request"));
        tokio::pin!(replacement);
        tokio::select! {
            _ = &mut replacement => panic!("turn acquired session before menu shutdown"),
            _ = menu.cancellation.cancelled() => {}
        }
        assert!(registry.complete(&menu.operation_id).await);
        let turn = replacement.await.unwrap();
        assert!(!registry.complete(&menu.operation_id).await);
        assert_eq!(registry.active_session_ids().await, ["session"]);
        assert!(!turn.cancellation.is_cancelled());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn chat_admission_rejects_the_same_session_across_request_aliases() {
        let home = ScopedChatHome::new();
        let state = chat_test_state(&home);
        let session_id = "11111111-1111-4111-8111-111111111111";
        let request = |request_id: &str| ChatRequest {
            isolated_workspace: None,
            reasoning_effort: None,
            message: "hold this turn".into(),
            working_dir: Some(home._dir.path().to_path_buf()),
            provider: None,
            session_id: Some(session_id.into()),
            request_id: Some(request_id.into()),
            images: Vec::new(),
            approval_mode: Some(crate::approval_mode::ApprovalMode::Auto),
            interactive_user_input: None,
        };

        let first = chat_stream(
            State(state.clone()),
            axum::Extension(SessionMode::Vscode),
            Json(request("request-a")),
        )
        .await
        .into_response();
        let second = chat_stream(
            State(state.clone()),
            axum::Extension(SessionMode::Vscode),
            Json(request("request-b")),
        )
        .await
        .into_response();
        let first_status = first.status();
        let second_status = second.status();

        state.active_chats.cancel_all().await;
        drop((first, second));
        tokio::task::yield_now().await;

        assert_eq!(first_status, StatusCode::OK);
        assert_eq!(
            second_status,
            StatusCode::CONFLICT,
            "a distinct request alias must not bypass same-session admission"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn active_chat_listing_exposes_real_sessions_not_request_aliases() {
        let home = ScopedChatHome::new();
        let state = chat_test_state(&home);
        let session_id = "22222222-2222-4222-8222-222222222222";
        let response = chat_stream(
            State(state.clone()),
            axum::Extension(SessionMode::Vscode),
            Json(ChatRequest {
                isolated_workspace: None,
                reasoning_effort: None,
                message: "hold this turn".into(),
                working_dir: Some(home._dir.path().to_path_buf()),
                provider: None,
                session_id: Some(session_id.into()),
                request_id: Some("request-only-alias".into()),
                images: Vec::new(),
                approval_mode: Some(crate::approval_mode::ApprovalMode::Auto),
                interactive_user_input: None,
            }),
        )
        .await
        .into_response();

        let active = active_chat_sessions(State(state.clone()))
            .await
            .into_response();
        let bytes = axum::body::to_bytes(active.into_body(), usize::MAX)
            .await
            .unwrap();
        let active_ids: Vec<String> = serde_json::from_slice(&bytes).unwrap();

        state.active_chats.cancel_all().await;
        drop(response);
        tokio::task::yield_now().await;

        assert_eq!(active_ids, vec![session_id.to_string()]);
    }

    #[tokio::test]
    async fn stale_chat_cleanup_cannot_remove_a_replacement_operation() {
        let registry = ActiveChatRegistry::default();
        let first = registry.admit(Some("session-1"), None).await.unwrap();
        assert!(registry.complete(&first.operation_id).await);
        let replacement = registry.admit(Some("session-1"), None).await.unwrap();

        assert!(!registry.complete(&first.operation_id).await);

        assert!(
            registry
                .active_session_ids()
                .await
                .iter()
                .any(|session| session == "session-1"),
            "cleanup for an older operation must compare identity before removal"
        );
        registry.complete(&replacement.operation_id).await;
    }

    #[tokio::test]
    async fn chat_panic_cleanup_removes_operation_and_allows_resubmit() {
        let active_chats = ActiveChatRegistry::default();
        let admission = active_chats.admit(Some("session-1"), None).await.unwrap();

        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<ChatEvent>();
        let cleanup_chats = active_chats.clone();
        let cleanup_op = admission.operation_id.clone();
        active_chats
            .bind_session(&cleanup_op, "canonical-session")
            .await
            .unwrap();
        let terminal_sent = std::sync::atomic::AtomicBool::new(false);

        let inner = tokio::spawn(async move {
            panic!("simulated secret panic payload");
            #[allow(unreachable_code)]
            anyhow::Ok(())
        });
        finalize_chat_task(
            inner,
            &event_tx,
            &cleanup_chats,
            &cleanup_op,
            "session-1",
            &terminal_sent,
        )
        .await;

        let events: Vec<_> = (0..10).filter_map(|_| event_rx.try_recv().ok()).collect();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ChatEvent::Error { message } if message == "chat task failed")),
            "panic must produce a redacted Error event"
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                ChatEvent::Done { session_id, .. } if session_id == "canonical-session"
            )),
            "panic must produce a Done event with the canonical session id"
        );

        assert!(
            !active_chats
                .active_session_ids()
                .await
                .iter()
                .any(|s| s == "session-1"),
            "panic cleanup must remove the active-chat record"
        );

        let second = active_chats.admit(Some("session-1"), None).await;
        assert!(
            second.is_ok(),
            "same session must be able to submit again after panic cleanup"
        );
    }

    #[tokio::test]
    async fn chat_panic_cleanup_preserves_task_local_context() {
        let active_chats = ActiveChatRegistry::default();
        let admission = active_chats.admit(Some("session-1"), None).await.unwrap();

        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<ChatEvent>();
        let cleanup_chats = active_chats.clone();
        let cleanup_op = admission.operation_id.clone();
        let terminal_sent = std::sync::atomic::AtomicBool::new(false);

        let session_id = uuid::Uuid::new_v4();
        let ctx = CurrentContext {
            mode: Some(atomcode_telemetry::SessionMode::Headless),
            repo_origin: None,
            session_id: Some(session_id),
            ..CurrentContext::current()
        };

        let inner = tokio::spawn(async move {
            CurrentContext::scope(ctx, || async move {
                let current = CurrentContext::current();
                assert!(current.mode.is_some(), "mode must propagate across spawn");
                assert_eq!(current.session_id, Some(session_id));
                Ok(())
            })
            .await
        });
        finalize_chat_task(
            inner,
            &event_tx,
            &cleanup_chats,
            &cleanup_op,
            "session-1",
            &terminal_sent,
        )
        .await;

        let events: Vec<_> = (0..10).filter_map(|_| event_rx.try_recv().ok()).collect();
        assert!(
            !events.iter().any(|e| matches!(e, ChatEvent::Error { .. })),
            "successful task with task-local context must not produce an Error"
        );

        assert!(
            !active_chats
                .active_session_ids()
                .await
                .iter()
                .any(|s| s == "session-1"),
            "cleanup must run after successful task"
        );
    }

    #[tokio::test]
    async fn chat_panic_after_terminal_does_not_emit_a_second_done() {
        let active_chats = ActiveChatRegistry::default();
        let admission = active_chats.admit(Some("session-1"), None).await.unwrap();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<ChatEvent>();
        let terminal_sent = std::sync::atomic::AtomicBool::new(true);

        let inner = tokio::spawn(async move {
            panic!("panic after terminal");
            #[allow(unreachable_code)]
            anyhow::Ok(())
        });
        finalize_chat_task(
            inner,
            &event_tx,
            &active_chats,
            &admission.operation_id,
            "session-1",
            &terminal_sent,
        )
        .await;

        let events: Vec<_> = (0..10).filter_map(|_| event_rx.try_recv().ok()).collect();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ChatEvent::Error { .. })),
            "the supervisor must still report the panic"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, ChatEvent::Done { .. })),
            "the supervisor must not emit a second terminal"
        );
        assert!(active_chats.active_session_ids().await.is_empty());
    }

    #[tokio::test]
    async fn stop_accepts_both_session_and_request_aliases() {
        let registry = ActiveChatRegistry::default();
        let by_request = registry
            .admit(Some("session-1"), Some("request-1"))
            .await
            .unwrap();
        assert!(registry.stop_alias("request-1").await);
        assert!(by_request.cancellation.is_cancelled());
        registry.complete(&by_request.operation_id).await;

        let by_session = registry
            .admit(Some("session-2"), Some("request-2"))
            .await
            .unwrap();
        assert!(registry.stop_alias("session-2").await);
        assert!(by_session.cancellation.is_cancelled());
        registry.complete(&by_session.operation_id).await;
    }

    /// A stop is answered at once, the session is free a little later. A message sent
    /// in between waits for that instead of being refused as busy.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_message_after_stop_waits_for_the_stopping_turn() {
        let registry = ActiveChatRegistry::default();
        let first = registry
            .admit(Some("session"), Some("request-1"))
            .await
            .unwrap();
        assert!(
            registry
                .admit(Some("session"), Some("request-2"))
                .await
                .is_err(),
            "a turn nobody stopped keeps its session"
        );
        assert!(registry.stop_alias("session").await);
        let next = tokio::spawn({
            let registry = registry.clone();
            async move { registry.admit(Some("session"), Some("request-2")).await }
        });
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(!next.is_finished());
        registry.complete(&first.operation_id).await;
        let next = next.await.unwrap().unwrap();
        assert!(!next.cancellation.is_cancelled());

        // One that never lets go does not hold the message forever.
        assert!(registry.stop_alias("session").await);
        assert!(registry
            .admit(Some("session"), Some("request-3"))
            .await
            .is_err());
        registry.complete(&next.operation_id).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn chat_without_turn_finished_never_emits_done() {
        use atomcode_capabilities::session::{
            PresentationFile, SessionManager, SessionMeta, StorageOwner,
        };

        let home = ScopedChatHome::new();
        let working_dir = home._dir.path().to_path_buf();
        let mut config = Config::with_default_provider("main");
        config.providers.insert(
            "main".into(),
            test_provider("test-model", "http://127.0.0.1:9/v1".into()),
        );
        config.save(&Config::default_path()).unwrap();

        let session_id = "33333333-3333-4333-8333-333333333333";
        let manager = SessionManager::for_project(
            &working_dir,
            &atomcode_coding::config::product_dirs_from_env(),
        );
        let lease = manager.acquire_lease(session_id).unwrap();
        let mut meta = SessionMeta::new(session_id, working_dir.to_string_lossy(), 1);
        meta.owner = StorageOwner::Native;
        manager
            .commit_native_import(
                &lease,
                Some(&atomcode_kernel::message::SessionSnapshot::new(Vec::new())),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();

        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let active_chats = ActiveChatRegistry::default();
        let admission = active_chats.admit(Some(session_id), None).await.unwrap();
        let operation_id = admission.operation_id.clone();
        process_chat_request(
            ChatRequest {
                isolated_workspace: None,
                reasoning_effort: None,
                message: "this runtime cannot acquire the held session".into(),
                working_dir: Some(working_dir),
                provider: Some("main".into()),
                session_id: Some(session_id.into()),
                request_id: None,
                images: Vec::new(),
                approval_mode: Some(crate::approval_mode::ApprovalMode::Auto),
                interactive_user_input: None,
            },
            event_tx,
            admission.cancellation,
            admission.operation_id,
            active_chats.clone(),
            chat_test_telemetry(&home),
            permission_bridge::PermissionResponders::new(),
            permission_bridge::UserInputResponders::new(),
            false,
            false,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await
        .unwrap();
        active_chats.complete(&operation_id).await;
        drop(lease);

        let mut events = Vec::new();
        while let Ok(event) = event_rx.try_recv() {
            events.push(event);
        }
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ChatEvent::Error { .. })),
            "the missing runtime terminal must be surfaced as an error"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, ChatEvent::Done { .. })),
            "Done requires an authoritative TurnFinished"
        );
    }

    async fn spawn_openai_sse(
        response_text: &str,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<String>,
        tokio::task::JoinHandle<()>,
    ) {
        spawn_openai_sse_with_finish(response_text, None).await
    }

    /// The same mock, but able to say the response was CUT OFF
    /// (`finish_reason: "length"`) — which is how a model reports that it ran
    /// out of room, and what the daemon must refuse to insert.
    async fn spawn_openai_sse_with_finish(
        response_text: &str,
        finish_reason: Option<&str>,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<String>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock provider");
        let address = listener.local_addr().expect("mock provider address");
        let (request_tx, request_rx) = tokio::sync::oneshot::channel();
        let payload = serde_json::json!({
            "choices": [{
                "delta": { "content": response_text },
                "finish_reason": finish_reason,
            }]
        });
        let sse = format!("data: {payload}\n\ndata: [DONE]\n\n");
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept provider request");
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let read = stream
                    .read(&mut buffer)
                    .await
                    .expect("read provider request");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let Some(header_end) = request
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .map(|index| index + 4)
                else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or_default();
                if request.len() >= header_end + content_length {
                    break;
                }
            }
            let _ = request_tx.send(String::from_utf8_lossy(&request).into_owned());
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write provider response");
        });
        (format!("http://{address}/v1"), request_rx, task)
    }

    /// A `/chat` turn against a model that answers one request at a time, and
    /// only when the test lets it.
    struct SteeredChat {
        app: Router,
        events: mpsc::UnboundedReceiver<ChatEvent>,
        requests: mpsc::UnboundedReceiver<String>,
        answers: mpsc::UnboundedSender<&'static str>,
        active_chats: ActiveChatRegistry,
        turn: tokio::task::JoinHandle<()>,
        _home: ScopedChatHome,
    }

    const STEERED_SESSION: &str = "55555555-5555-4555-8555-555555555555";

    impl SteeredChat {
        async fn start() -> Self {
            use atomcode_capabilities::session::{
                PresentationFile, SessionManager, SessionMeta, StorageOwner,
            };
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let home = ScopedChatHome::new();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let (requests_tx, requests) = mpsc::unbounded_channel();
            let (answers, mut answers_rx) = mpsc::unbounded_channel::<&'static str>();
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let mut request = Vec::new();
                    let mut buffer = [0_u8; 8192];
                    while let Ok(read @ 1..) = stream.read(&mut buffer).await {
                        request.extend_from_slice(&buffer[..read]);
                        let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                        let Some((head, body)) = text.split_once("\r\n\r\n") else {
                            continue;
                        };
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|length| length.trim().parse::<usize>().ok());
                        if body.len() >= length.unwrap_or_default() {
                            break;
                        }
                    }
                    let request = String::from_utf8_lossy(&request).into_owned();
                    // Naming the session is a request of its own, beside the turn.
                    let answer = if request.contains("You name conversations") {
                        "a title"
                    } else {
                        let _ = requests_tx.send(request);
                        let Some(answer) = answers_rx.recv().await else {
                            return;
                        };
                        answer
                    };
                    let payload = serde_json::json!({
                        "choices": [{ "delta": { "content": answer }, "finish_reason": "stop" }]
                    });
                    let sse = format!("data: {payload}\n\ndata: [DONE]\n\n");
                    let _ = stream
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                                 content-length: {}\r\nconnection: close\r\n\r\n{sse}",
                                sse.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                }
            });
            let mut config = Config::with_default_provider("main");
            config
                .providers
                .insert("main".into(), test_provider("deepseek-v4-flash", url));
            config.save(&Config::default_path()).unwrap();

            let state = chat_test_state(&home);
            let active_chats = state.active_chats.clone();
            let app = chat_message_routes().with_state(state);
            let admission = active_chats
                .admit(Some(STEERED_SESSION), None)
                .await
                .unwrap();
            let (event_tx, events) = mpsc::unbounded_channel();
            let telemetry = chat_test_telemetry(&home);
            let chats = active_chats.clone();
            let working_dir = home._dir.path().join("project");
            std::fs::create_dir_all(&working_dir).unwrap();
            let manager = SessionManager::for_project(
                &working_dir,
                &atomcode_coding::config::product_dirs_from_env(),
            );
            let lease = manager.acquire_lease(STEERED_SESSION).unwrap();
            let mut meta = SessionMeta::new(STEERED_SESSION, working_dir.to_string_lossy(), 1);
            meta.owner = StorageOwner::Native;
            manager
                .commit_native_import(
                    &lease,
                    Some(&atomcode_kernel::message::SessionSnapshot::new(Vec::new())),
                    Some(&PresentationFile::default()),
                    &meta,
                )
                .unwrap();
            drop(lease);
            let turn = tokio::spawn(async move {
                let operation_id = admission.operation_id.clone();
                process_chat_request(
                    ChatRequest {
                        isolated_workspace: None,
                        reasoning_effort: None,
                        message: "first question".into(),
                        working_dir: Some(working_dir),
                        provider: Some("main".into()),
                        session_id: Some(STEERED_SESSION.into()),
                        request_id: None,
                        images: Vec::new(),
                        approval_mode: Some(crate::approval_mode::ApprovalMode::Auto),
                        interactive_user_input: None,
                    },
                    event_tx,
                    admission.cancellation,
                    operation_id.clone(),
                    chats.clone(),
                    telemetry,
                    permission_bridge::PermissionResponders::new(),
                    permission_bridge::UserInputResponders::new(),
                    false,
                    false,
                    Arc::new(std::sync::atomic::AtomicBool::new(false)),
                )
                .await
                .unwrap();
                chats.complete(&operation_id).await;
            });
            Self {
                app,
                events,
                requests,
                answers,
                active_chats,
                turn,
                _home: home,
            }
        }

        async fn steer(&self, session: &str, id: &str, message: &str) -> serde_json::Value {
            use tower::ServiceExt as _;
            let body = serde_json::json!({
                "session_id": session, "client_input_id": id, "message": message,
            });
            let response = self
                .app
                .clone()
                .oneshot(
                    axum::http::Request::post("/chat/steer")
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }

        async fn request(&mut self) -> String {
            tokio::time::timeout(std::time::Duration::from_secs(20), self.requests.recv())
                .await
                .expect("the model is asked")
                .unwrap()
        }

        /// What the page is told, once the turn is over: text, interjections and ends.
        async fn story(&mut self) -> Vec<String> {
            tokio::time::timeout(std::time::Duration::from_secs(20), &mut self.turn)
                .await
                .expect("the turn ends")
                .unwrap();
            let mut story = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                story.push(match event {
                    ChatEvent::TextDelta { content } => format!("text {content}"),
                    ChatEvent::Steered { client_input_id } => format!("steered {client_input_id}"),
                    ChatEvent::SteerWithdrawn { client_input_id } => {
                        format!("withdrawn {client_input_id}")
                    }
                    ChatEvent::InputWithdrawn => "opening message withdrawn".into(),
                    ChatEvent::Done { .. } => "done".into(),
                    ChatEvent::Stopped => "stopped".into(),
                    ChatEvent::Error { message, .. } => format!("error {message}"),
                    _ => continue,
                });
            }
            story
        }
    }

    // #1556: a message sent while a `/chat` turn runs could only wait for its end.
    #[tokio::test]
    async fn a_message_sent_into_a_running_chat_turn_is_answered_by_that_turn() {
        let mut chat = SteeredChat::start().await;
        assert!(chat.request().await.contains("first question"));
        assert_eq!(
            chat.steer(STEERED_SESSION, "steer-1", "also check the docs")
                .await,
            serde_json::json!({ "accepted": true })
        );
        // The same message sent again is not a second one.
        assert_eq!(
            chat.steer(STEERED_SESSION, "steer-1", "also check the docs")
                .await["accepted"],
            true
        );
        chat.answers.send("first answer").unwrap();
        let second = chat.request().await;
        assert_eq!(second.matches("also check the docs").count(), 1, "{second}");
        chat.answers.send("second answer").unwrap();
        assert_eq!(
            chat.story().await,
            [
                "text first answer",
                "steered steer-1",
                "text second answer",
                "done"
            ]
        );
    }

    // The runtime goes with the turn, so a message that arrived at its very end
    // was lost with it.
    #[tokio::test]
    async fn a_chat_does_not_end_while_a_message_is_on_its_way() {
        let mut chat = SteeredChat::start().await;
        chat.request().await;
        let operation = chat.active_chats.inner.read().await.aliases[STEERED_SESSION].clone();
        let steers = chat.active_chats.steers(&operation).await;
        steers.hold("slow");
        chat.answers.send("first answer").unwrap();
        // Long enough for the turn to be over but for that message.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!chat.turn.is_finished());
        assert_eq!(
            chat.steer(STEERED_SESSION, "steer-1", "one more thing")
                .await["accepted"],
            true
        );
        assert!(chat.request().await.contains("one more thing"));
        assert!(steers.withdrawn("slow"));
        chat.answers.send("second answer").unwrap();
        assert_eq!(
            chat.story().await,
            [
                "text first answer",
                "steered steer-1",
                "text second answer",
                "done"
            ]
        );
    }

    #[tokio::test]
    async fn a_message_for_a_chat_that_is_not_running_is_not_accepted() {
        let mut chat = SteeredChat::start().await;
        chat.request().await;
        let refused = serde_json::json!({ "accepted": false, "reason": "not_running" });
        assert_eq!(
            chat.steer("another-session", "steer-1", "hello").await,
            refused
        );
        chat.answers.send("answer").unwrap();
        assert_eq!(chat.story().await, ["text answer", "done"]);
        assert_eq!(
            chat.steer(STEERED_SESSION, "steer-2", "late").await,
            refused
        );
        assert!(chat.requests.try_recv().is_err(), "it opened a turn");
    }

    #[tokio::test]
    async fn stopping_a_chat_gives_back_the_message_it_had_not_read() {
        let mut chat = SteeredChat::start().await;
        chat.request().await;
        assert_eq!(
            chat.steer(STEERED_SESSION, "steer-1", "also check the docs")
                .await["accepted"],
            true
        );
        assert!(chat.active_chats.stop_alias(STEERED_SESSION).await);
        assert_eq!(
            chat.steer(STEERED_SESSION, "steer-2", "and the tests")
                .await,
            serde_json::json!({ "accepted": false, "reason": "not_running" })
        );
        let story = chat.story().await;
        assert_eq!(story[0], "withdrawn steer-1", "{story:?}");
        assert!(
            !story.iter().any(|event| event.starts_with("steered")
                || event.contains("steer-2")
                || event == "opening message withdrawn"),
            "{story:?}"
        );
    }

    fn test_provider(
        model: &str,
        base_url: String,
    ) -> atomcode_config::config::provider::ProviderConfig {
        atomcode_config::config::provider::ProviderConfig {
            api_key_is_resolved: false,
            headers: Default::default(),
            provider_type: "openai".into(),
            api_key: Some("test-key".into()),
            model: model.into(),
            base_url: Some(base_url),
            system_prompt: None,
            supports_vision: None,
            user_agent: None,
            context_window: 128_000,
            max_tokens: Some(1024),
            thinking_type: None,
            thinking_keep: None,
            reasoning_history: None,
            reasoning_effort: None,
            reasoning_effort_levels: None,
            alias: None,
            desc: None,
            alias_en: None,
            desc_en: None,
            thinking_enabled: None,
            thinking_budget: None,
            skip_tls_verify: false,
            ephemeral: false,
            capable_model: None,
            retry_max_attempts: None,
            response_header_timeout_secs: None,
        }
    }

    // 回归：远程 HTTP MCP 服务器在 `/mcp/status` 面板显示为空。根因之一是 in-flight
    // （仍在 initialize() 途中）的服务器既不在 servers、也不在 failed_servers → 被
    // server_statuses() 略过 → 面板空。修复：把配置里有、但 registry 尚未记录的服务器
    // 补成 connecting，让面板在连接窗口里就有东西显示，而不是空列表。
    #[test]
    fn merge_surfaces_configured_servers_as_connecting() {
        use atomcode_capabilities::mcp::ServerStatus;
        let statuses = vec![
            ("connected-srv".to_string(), ServerStatus::Connected),
            (
                "failed-srv".to_string(),
                ServerStatus::Failed("boom".to_string()),
            ),
        ];
        let configured = vec![
            "connected-srv".to_string(),
            "failed-srv".to_string(),
            "pending-srv".to_string(),
        ];
        let merged: std::collections::HashMap<_, _> =
            merge_configured_mcp_statuses(statuses, &configured)
                .into_iter()
                .collect();
        assert_eq!(merged.len(), 3);
        assert!(matches!(
            merged.get("connected-srv"),
            Some(ServerStatus::Connected)
        ));
        assert!(matches!(
            merged.get("failed-srv"),
            Some(ServerStatus::Failed(_))
        ));
        // The not-yet-connected configured server is visible as connecting, not dropped.
        assert!(matches!(
            merged.get("pending-srv"),
            Some(ServerStatus::Connecting)
        ));
    }

    #[test]
    fn merge_keeps_registry_status_over_synthetic_connecting() {
        use atomcode_capabilities::mcp::ServerStatus;
        // A server already known as Failed/Connected must NOT be downgraded to the
        // synthetic Connecting just because it's also in the config file.
        let merged = merge_configured_mcp_statuses(
            vec![("s".to_string(), ServerStatus::Failed("x".to_string()))],
            &["s".to_string()],
        );
        assert_eq!(merged.len(), 1);
        assert!(matches!(merged[0].1, ServerStatus::Failed(_)));
    }

    #[test]
    fn merge_no_config_is_identity() {
        use atomcode_capabilities::mcp::ServerStatus;
        let merged =
            merge_configured_mcp_statuses(vec![("s".to_string(), ServerStatus::Connected)], &[]);
        assert_eq!(merged.len(), 1);
        assert!(matches!(merged[0].1, ServerStatus::Connected));
    }

    #[test]
    fn blocked_untrusted_servers_are_excluded_from_server_rows() {
        use atomcode_capabilities::mcp::ServerStatus;
        // A withheld (untrusted-project) server is reported via the response's
        // `blocked[]` list, NOT as a server row — otherwise the webui renders it
        // twice (once as a "blocked" status row, once in the blocked banner).
        let rows = build_mcp_server_rows(
            vec![
                ("ok".to_string(), ServerStatus::Connected),
                ("evil".to_string(), ServerStatus::BlockedUntrusted),
            ],
            |_| 0,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "ok");
    }

    // 回归：daemon 解析工作目录→物理会话桶名的 hash 必须与 native 会话存储命名目录
    // 用的 hash 完全一致。曾经 daemon 自持一份用 `str::hash`（而非 `Path::hash`）的
    // 拷贝，对同一路径算出不同 hash → `/project` 指向磁盘上不存在的桶 → webui 退化成
    // 按可变的 `working_dir` 字段匹配会话，导致跨项目串台。
    #[test]
    fn daemon_hash_path_matches_shared_project_bucket_naming() {
        for p in [
            "/Users/theo/Documents/workspace/atomcode",
            "/Users/theo/Desktop",
            "/tmp/nested/proj/",
            "/",
        ] {
            let path = std::path::Path::new(p);
            assert_eq!(
                hash_path(path),
                atomcode_config::util::stable_project_hash(path),
                "daemon hash for {p:?} diverged from the shared bucket naming"
            );
        }
    }

    #[test]
    fn response_project_hash_matches_session_bucket_hash() {
        let path = std::path::Path::new("/tmp/nested/proj/");
        assert_eq!(
            response_project_hash(path),
            hash_path(path),
            "session create/append responses must return the physical session bucket hash"
        );
    }

    #[test]
    fn catalog_consumers_keep_valid_entries_when_an_orphan_sidecar_is_diagnosed() {
        use atomcode_capabilities::session::{SessionManager, SessionMeta};

        let tmp = tempfile::tempdir().unwrap();
        let bucket = tmp.path().join("0123456789abcdef");
        let manager = SessionManager::with_root(&bucket);
        manager
            .write_meta(&SessionMeta::new("valid", "/project", 1))
            .unwrap();
        manager
            .save_snapshot(
                "orphan",
                &atomcode_kernel::message::SessionSnapshot::new(Vec::new()),
            )
            .unwrap();

        let scan = catalog_scan_in_root(tmp.path())
            .expect("an unrelated damaged session must not hide valid catalog entries");

        assert_eq!(scan.entries.len(), 1);
        assert_eq!(scan.entries[0].id, "valid");
        assert_eq!(scan.diagnostics.len(), 1);
        assert!(scan.diagnostics[0]
            .message
            .contains("sidecars but no metadata"));
    }

    #[test]
    fn daemon_project_listing_repairs_placeholder_session_names() {
        use atomcode_capabilities::session::{
            PresentationFile, SessionManager, SessionMeta, StorageOwner,
        };

        let tmp = tempfile::tempdir().unwrap();
        let project_bucket = "0123456789abcdef";
        let session_id = "historical-session";
        let manager = SessionManager::with_root(tmp.path().join(project_bucket));
        let lease = manager.acquire_lease(session_id).unwrap();
        let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
            atomcode_kernel::message::Message::user("修复 VS Code 历史标题"),
        ]);
        let mut meta = SessionMeta::new(session_id, tmp.path().to_string_lossy(), 1);
        meta.owner = StorageOwner::Native;
        meta.message_count = 1;
        manager
            .commit_native_import(
                &lease,
                Some(&snapshot),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();
        drop(lease);

        let sessions = list_sessions_in_root(tmp.path(), project_bucket, None).unwrap();

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].name, "修复 VS Code 历史标题");
        assert_eq!(
            manager.read_meta(session_id).unwrap().name,
            "修复 VS Code 历史标题"
        );
    }

    #[test]
    fn daemon_project_listing_displays_the_title_committed_for_an_attachment_prompt() {
        use atomcode_capabilities::session::{SessionManager, SessionMeta, StorageOwner};
        use atomcode_kernel::session::{LoggedEvent, SessionEvent, SessionHeader};

        let tmp = tempfile::tempdir().unwrap();
        let project_bucket = "0123456789abcdef";
        let session_id = "ide-session";
        let manager = SessionManager::with_root(tmp.path().join(project_bucket));
        let lease = manager.acquire_lease(session_id).unwrap();
        let mut meta = SessionMeta::new(session_id, tmp.path().to_string_lossy(), 1);
        meta.owner = StorageOwner::Native;
        meta.message_count = 1;
        manager
            .create_event_session(&lease, &SessionHeader::new(session_id), &meta)
            .unwrap();

        let text = "The user has attached the following file(s)/selection(s) for context. \
The content is provided inline below — DO NOT use read_file to re-read them.\n\n\
File: login.ts\n```ts\nlet timeout = 10;\n```\n\nUser question: 修复登录超时"
            .to_owned();
        let fact = |seq, event| LoggedEvent { seq, at: 0, event };
        manager
            .append_events(
                &lease,
                &[
                    fact(1, SessionEvent::TurnStart { turn: 1 }),
                    fact(
                        2,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text,
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        let listed_name = || {
            list_sessions_in_root(tmp.path(), project_bucket, None)
                .unwrap()
                .remove(0)
                .name
        };
        assert_eq!(listed_name(), "修复登录超时", "placeholder fallback");

        let automatic_title = |title: &str| SessionEvent::Titled {
            turn: 1,
            title: title.to_owned(),
            user_set: false,
        };
        manager
            .append_events(&lease, &[fact(3, automatic_title("登录超时修复"))])
            .unwrap();
        assert_eq!(
            listed_name(),
            "登录超时修复",
            "title projected from the log"
        );

        manager.rename(session_id, "登录问题排查").unwrap();
        manager
            .append_events(&lease, &[fact(4, automatic_title("较晚生成的标题"))])
            .unwrap();
        assert_eq!(listed_name(), "登录问题排查", "manual rename wins");
    }

    #[test]
    fn daemon_project_listing_marks_a_session_another_runtime_is_running() {
        use atomcode_capabilities::session::{
            SessionActivity, SessionManager, SessionMeta, StorageOwner,
        };
        use atomcode_kernel::session::{LoggedEvent, SessionEvent, SessionHeader};

        let tmp = tempfile::tempdir().unwrap();
        let project_bucket = "0123456789abcdef";
        let session_id = "open-in-a-terminal";
        let manager = SessionManager::with_root(tmp.path().join(project_bucket));
        let lease = manager.acquire_lease(session_id).unwrap();
        let mut meta = SessionMeta::new(session_id, tmp.path().to_string_lossy(), 1);
        meta.owner = StorageOwner::Native;
        meta.message_count = 1;
        manager
            .create_event_session(&lease, &SessionHeader::new(session_id), &meta)
            .unwrap();
        let fact = |seq, event| LoggedEvent { seq, at: 0, event };
        manager
            .append_events(
                &lease,
                &[
                    fact(1, SessionEvent::TurnStart { turn: 1 }),
                    fact(
                        2,
                        SessionEvent::UserMessage {
                            turn: 1,
                            text: "继续".into(),
                            images: vec![],
                        },
                    ),
                ],
            )
            .unwrap();

        let sessions = list_sessions_in_root(tmp.path(), project_bucket, None).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].activity, Some(SessionActivity::Running));
        assert_eq!(
            serde_json::to_value(&sessions[0]).unwrap()["activity"],
            "running"
        );

        assert!(
            !sessions[0].opens_in_place,
            "a lease this daemon's runtimes do not own is another terminal's"
        );

        drop(lease);
        let sessions = list_sessions_in_root(tmp.path(), project_bucket, None).unwrap();
        assert_eq!(
            sessions[0].activity, None,
            "a released session is not running"
        );
        assert!(serde_json::to_value(&sessions[0])
            .unwrap()
            .get("activity")
            .is_none());
    }

    #[tokio::test]
    async fn daemon_listing_keeps_a_zero_count_session_with_valid_inflight_work() {
        use atomcode_capabilities::session::{
            PresentationFile, SessionManager, SessionMeta, SnapshotHook, StorageOwner,
        };
        use atomcode_kernel::hook::LifecycleHooks;
        use atomcode_kernel::message::{Conversation, Message, SessionSnapshot};

        // `SnapshotHook` below resolves its sidecar root from `$ATOMCODE_HOME`,
        // which is process-wide: without the guard this test would read whatever
        // another test left behind, or write into a tree that test then deletes.
        let _home = ScopedChatHome::new();
        let tmp = tempfile::tempdir().unwrap();
        let project_bucket = "0123456789abcdef";
        let session_id = "running-first-turn";
        let manager =
            std::sync::Arc::new(SessionManager::with_root(tmp.path().join(project_bucket)));
        let lease = manager.acquire_lease(session_id).unwrap();
        let mut meta = SessionMeta::new(session_id, tmp.path().to_string_lossy(), 1);
        meta.owner = StorageOwner::Native;
        manager
            .commit_native_import(
                &lease,
                Some(&SessionSnapshot::new(Vec::new())),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();

        let hook = SnapshotHook::new(
            manager.clone(),
            session_id,
            tmp.path().to_string_lossy(),
            &atomcode_coding::config::product_dirs_from_env(),
        )
        .with_lease(lease);
        let mut conversation = Conversation::default();
        conversation.push(Message::user("正在执行的首轮任务"));
        hook.turn_start(&mut conversation).await;

        let sessions = list_sessions_in_root(tmp.path(), project_bucket, None).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, session_id);
        assert_eq!(
            sessions[0].message_count, 0,
            "catalog meta remains canonical until turn completion"
        );
        let projects = projects_from_catalog(
            tmp.path(),
            catalog_scan_in_root(tmp.path()).unwrap().entries,
            None,
        );
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].session_count, sessions.len());
    }

    #[test]
    fn project_counts_match_visible_sessions_with_empty_and_fork_records() {
        use atomcode_capabilities::session::{
            CatalogLocation, ForkInfo, SessionManager, SessionMeta, StorageOwner,
        };
        let tmp = tempfile::tempdir().unwrap();
        let bucket = "0123456789abcdef";
        let manager = SessionManager::with_root(tmp.path().join(bucket));
        for (id, messages, fork) in [
            ("unused-empty", 0, false),
            ("active-empty", 0, false),
            ("conversation", 1, false),
            ("fork", 1, true),
        ] {
            let mut meta = SessionMeta::new(id, tmp.path().to_string_lossy(), 1);
            meta.owner = StorageOwner::Native;
            meta.message_count = messages;
            if fork {
                meta.updated_at = 2;
                meta.fork_info = Some(ForkInfo {
                    root_id: "conversation".into(),
                    parent_id: "conversation".into(),
                    forked_at_ms: 2,
                    base_message_count: 1,
                    base_turn_count: 0,
                });
            }
            manager.write_meta(&meta).unwrap();
        }
        let active = CatalogLocation {
            id: "active-empty".into(),
            project_bucket: bucket.into(),
        };
        for (active, expected) in [(Some(&active), 2), (None, 1)] {
            let projects = projects_from_catalog(
                tmp.path(),
                catalog_scan_in_root(tmp.path()).unwrap().entries,
                active,
            );
            let sessions = list_sessions_in_root(tmp.path(), bucket, active).unwrap();
            assert_eq!(projects.len(), 1);
            assert_eq!(projects[0].session_count, expected);
            assert_eq!(projects[0].session_count, sessions.len());
        }
        let empty_bucket = "fedcba9876543210";
        SessionManager::with_root(tmp.path().join(empty_bucket))
            .write_meta(&SessionMeta::new("empty", "/empty-project", 1))
            .unwrap();
        let projects = projects_from_catalog(
            tmp.path(),
            catalog_scan_in_root(tmp.path()).unwrap().entries,
            None,
        );
        assert!(projects.iter().all(|project| project.hash != empty_bucket));
    }

    #[test]
    fn daemon_listing_exposes_only_the_active_empty_session() {
        use atomcode_capabilities::session::{CatalogLocation, SessionManager, SessionMeta};

        let tmp = tempfile::tempdir().unwrap();
        let project_bucket = "0123456789abcdef";
        let manager = SessionManager::with_root(tmp.path().join(project_bucket));
        for id in ["active-empty", "unused-empty"] {
            manager
                .write_meta(&SessionMeta::new(id, tmp.path().to_string_lossy(), 1))
                .unwrap();
        }
        let active = CatalogLocation {
            id: "active-empty".into(),
            project_bucket: project_bucket.into(),
        };

        let sessions = list_sessions_in_root(tmp.path(), project_bucket, Some(&active)).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "active-empty");
    }

    /// #1851: the WebUI lists a session whose first turn was cut off before
    /// it committed — the index counts 0, the log holds the conversation —
    /// and still hides one nothing was said in.
    #[test]
    fn a_session_with_an_unindexed_conversation_is_listed() {
        use atomcode_capabilities::session::{CatalogEntry, CatalogPresence};
        let root = tempfile::tempdir().unwrap();
        let entry = |id: &str, unindexed_conversation| CatalogEntry {
            id: id.into(),
            name: String::new(),
            fork_root_id: None,
            project_bucket: "0123456789abcdef".into(),
            working_dir: root.path().to_path_buf(),
            created_at_ms: 1,
            updated_at_ms: 1,
            message_count: 0,
            turn_count: 0,
            presence: CatalogPresence::NativeOnly,
            needs_newer_version: false,
            unindexed_conversation,
            origin: Default::default(),
        };
        assert!(catalog_entry_is_visible(
            root.path(),
            &entry("cut-off", true),
            None,
            &WorkingDirs::default()
        ));
        assert!(!catalog_entry_is_visible(
            root.path(),
            &entry("empty", false),
            None,
            &WorkingDirs::default()
        ));
    }

    #[test]
    fn active_catalog_identity_uses_the_physical_historical_bucket() {
        use atomcode_capabilities::session::{CatalogEntry, CatalogPresence};

        let working_dir = std::path::PathBuf::from("/project/current-name");
        let historical_bucket = "0123456789abcdef";
        assert_ne!(
            historical_bucket,
            atomcode_capabilities::session::SessionManager::project_hash(
                &working_dir,
                &atomcode_coding::config::product_dirs_from_env()
            )
        );
        let entry = CatalogEntry {
            id: "resumed-session".into(),
            name: "resumed".into(),
            fork_root_id: None,
            project_bucket: historical_bucket.into(),
            working_dir: working_dir.clone(),
            created_at_ms: 1,
            updated_at_ms: 1,
            message_count: 0,
            turn_count: 0,
            presence: CatalogPresence::NativeOnly,
            needs_newer_version: false,
            unindexed_conversation: false,
            origin: Default::default(),
        };

        let entries = [entry];
        let location =
            resolve_active_catalog_location(&entries, "resumed-session", &working_dir).unwrap();

        assert_eq!(location.project_bucket, historical_bucket);
        let binding = crate::live_hub::LiveBinding {
            hub_id: 1,
            id: 1,
            generation: 1,
            session_id: "resumed-session".into(),
            working_dir,
            provider: String::new(),
            provider_fingerprint: String::new(),
        };
        assert!(binding_targets_catalog_location(
            &entries,
            &binding,
            historical_bucket,
            "resumed-session"
        ));
        assert!(!binding_targets_catalog_location(
            &entries,
            &binding,
            "ffffffffffffffff",
            "resumed-session"
        ));
    }

    #[test]
    fn daemon_global_listing_and_search_use_repaired_session_names() {
        use atomcode_capabilities::session::{
            PresentationFile, SessionManager, SessionMeta, StorageOwner,
        };

        let tmp = tempfile::tempdir().unwrap();
        let project_bucket = "0123456789abcdef";
        let session_id = "searchable-history";
        let manager = SessionManager::with_root(tmp.path().join(project_bucket));
        let lease = manager.acquire_lease(session_id).unwrap();
        let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
            atomcode_kernel::message::Message::user("可搜索的历史标题"),
        ]);
        let mut meta = SessionMeta::new(session_id, tmp.path().to_string_lossy(), 1);
        meta.owner = StorageOwner::Native;
        meta.message_count = 1;
        meta.origin = atomcode_capabilities::session::manager::SessionOrigin::Scheduled;
        manager
            .commit_native_import(
                &lease,
                Some(&snapshot),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();
        drop(lease);

        let global = list_all_sessions_in_root(tmp.path(), None).unwrap();
        let search = search_sessions_by_name_in_root(tmp.path(), "可搜索", false).unwrap();

        assert_eq!(global.len(), 1);
        assert!(global[0].meta.scheduled);
        assert!(search[0].meta.scheduled);
        assert_eq!(global[0].meta.name, "可搜索的历史标题");
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].meta.id, session_id);
    }

    #[test]
    fn daemon_legacy_listing_repairs_name_without_cutting_over_storage() {
        let tmp = tempfile::tempdir().unwrap();
        let project_bucket = "0123456789abcdef";
        let project = tmp.path().join(project_bucket);
        std::fs::create_dir_all(&project).unwrap();
        let mut legacy: serde_json::Value =
            serde_json::from_slice(include_bytes!("../tests/fixtures/session/legacy_full.json"))
                .unwrap();
        let session_id = legacy["id"].as_str().unwrap().to_string();
        legacy["working_dir"] = serde_json::json!(tmp.path());
        legacy["name"] = serde_json::Value::String(format!("session-{session_id}"));
        legacy["user_renamed"] = serde_json::Value::Bool(false);
        legacy["ai_named"] = serde_json::Value::Bool(false);
        std::fs::write(
            project.join(format!("{session_id}.json")),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();

        let sessions = list_sessions_in_root(tmp.path(), project_bucket, None).unwrap();

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].name, "inspect this image");
        assert!(!project.join(format!("{session_id}.meta")).exists());
        assert!(!project.join(format!("{session_id}.snapshot")).exists());
        assert!(!project.join(format!("{session_id}.ui.json")).exists());
    }

    #[tokio::test]
    async fn unavailable_workspaces_leave_default_catalogs_but_keep_readable_history() {
        use atomcode_capabilities::session::{PresentationFile, SessionManager, SessionMeta};
        let root = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let bucket = "0123456789abcdef";
        let manager = SessionManager::with_root(root.path().join(bucket));
        let lease = manager.acquire_lease("history").unwrap();
        let mut meta = SessionMeta::new("history", workspace.path().to_string_lossy(), 1);
        meta.owner = atomcode_capabilities::session::StorageOwner::Native;
        meta.name = "saved automation".into();
        meta.message_count = 1;
        let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
            atomcode_kernel::message::Message::user("keep this history"),
        ]);
        manager
            .commit_native_import(
                &lease,
                Some(&snapshot),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();
        drop(lease);
        assert_eq!(
            list_all_sessions_in_root(root.path(), None).unwrap().len(),
            1
        );
        workspace.close().unwrap();
        assert!(list_all_sessions_in_root(root.path(), None)
            .unwrap()
            .is_empty());
        assert!(list_sessions_in_root(root.path(), bucket, None)
            .unwrap()
            .is_empty());
        assert!(projects_from_catalog(
            root.path(),
            catalog_scan_in_root(root.path()).unwrap().entries,
            None
        )
        .is_empty());
        assert!(search_sessions_by_name_in_root(root.path(), "saved", false)
            .unwrap()
            .is_empty());
        let history = search_sessions_by_name_in_root(root.path(), "", true).unwrap();
        assert_eq!(history.len(), 1);
        assert!(!history[0].meta.working_directory_available);
        assert_eq!(
            resolve_session_in_root(root.path(), "history")
                .unwrap()
                .unwrap()
                .meta
                .id,
            "history"
        );
        let loaded = manager.load_native_session("history").unwrap();
        assert_eq!(loaded.snapshot.messages[0].text, "keep this history");
        // The active conversation must not disappear if its directory is removed.
        let active = atomcode_capabilities::session::CatalogLocation {
            id: "history".into(),
            project_bucket: bucket.into(),
        };
        assert_eq!(
            list_all_sessions_in_root(root.path(), Some(&active))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn daemon_global_listing_keeps_latest_fifty_sessions() {
        use atomcode_capabilities::session::{SessionManager, SessionMeta};

        let tmp = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(tmp.path().join("0123456789abcdef"));
        for index in 0..51 {
            let id = format!("history-{index:02}");
            let mut meta = SessionMeta::new(&id, tmp.path().to_string_lossy(), index);
            meta.name = format!("history title {index:02}");
            meta.message_count = 1;
            manager.write_meta(&meta).unwrap();
        }

        let sessions = list_all_sessions_in_root(tmp.path(), None).unwrap();

        assert_eq!(sessions.len(), 50);
        assert_eq!(sessions[0].meta.id, "history-50");
        assert!(!sessions
            .iter()
            .any(|session| session.meta.id == "history-00"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn session_catalog_io_is_offloaded_and_single_flight() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let first_started = std::sync::Arc::new(AtomicBool::new(false));
        let first_started_in_task = std::sync::Arc::clone(&first_started);
        let (release_first, wait_for_release) = std::sync::mpsc::channel();
        let first = tokio::spawn(run_session_catalog_io(move || {
            first_started_in_task.store(true, Ordering::SeqCst);
            wait_for_release.recv().map_err(std::io::Error::other)?;
            Ok("first")
        }));

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !first_started.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("blocking catalog work should start off the runtime thread");

        let runtime_progressed = std::sync::Arc::new(AtomicBool::new(false));
        let runtime_progressed_in_task = std::sync::Arc::clone(&runtime_progressed);
        tokio::spawn(async move {
            runtime_progressed_in_task.store(true, Ordering::SeqCst);
        });
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !runtime_progressed.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("catalog file IO must not block the current-thread runtime");

        let second_started = std::sync::Arc::new(AtomicBool::new(false));
        let second_started_in_task = std::sync::Arc::clone(&second_started);
        let second = tokio::spawn(run_session_catalog_io(move || {
            second_started_in_task.store(true, Ordering::SeqCst);
            Ok("second")
        }));
        let overlapped = tokio::time::timeout(std::time::Duration::from_millis(50), async {
            while !second_started.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .is_ok();

        release_first.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap(), "first");
        assert_eq!(second.await.unwrap().unwrap(), "second");
        assert!(!overlapped, "catalog scans must execute one at a time");
    }

    // 回归：webui URL 刷新恢复只带短 id,必须能跨桶按 id 定位会话(且不受 /sessions
    // 的 50 条上限影响)。resolve_session_in_root 按文件名前缀扫桶:短前缀命中、
    // 完整 id 精确命中、未知 id 返回 None,并回带物理桶作为 project_hash。
    #[test]
    fn resolve_session_by_short_and_full_id_across_buckets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mk = |bucket: &str, wd: &str, id: &str| {
            use atomcode_capabilities::session::{
                PresentationFile, SessionManager, SessionMeta, StorageOwner,
            };
            let manager = SessionManager::with_root(root.join(bucket));
            let lease = manager.acquire_lease(id).unwrap();
            let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
                atomcode_kernel::message::Message::user("fixture"),
            ]);
            let mut meta = SessionMeta::new(id, wd, 1);
            meta.owner = StorageOwner::Native;
            meta.message_count = 1;
            manager
                .commit_native_import(
                    &lease,
                    Some(&snapshot),
                    Some(&PresentationFile::default()),
                    &meta,
                )
                .unwrap();
            id.to_string()
        };
        // A decoy in a different bucket + the real target.
        let _decoy = mk(
            "0000000000000000",
            "/proj/decoy",
            "00000000-0000-4000-8000-000000000000",
        );
        let target = mk(
            "1111111111111111",
            "/proj/target",
            "11111111-1111-4111-8111-111111111111",
        );

        // Short prefix resolves to the target and reports its physical bucket.
        let short = &target[..8];
        let found = resolve_session_in_root(root, short)
            .unwrap()
            .expect("short id should resolve");
        assert_eq!(found.project_hash, "1111111111111111");
        assert_eq!(found.meta.id, target);

        // Full id resolves exactly.
        let found_full = resolve_session_in_root(root, &target)
            .unwrap()
            .expect("full id should resolve");
        assert_eq!(found_full.meta.id, target);

        // Unknown id → None.
        assert!(resolve_session_in_root(root, "zzzzzzzz").unwrap().is_none());
    }

    // 回归：同一会话 id 出现在多个桶时,全局解析必须返回结构化 AmbiguousId
    // 错误(而不是被压平成 io::Error 后由 handler 报 500),由 /sessions/resolve
    // 映射为 409 并列出冲突位置。
    #[test]
    fn resolve_session_ambiguous_id_reports_all_locations() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mk = |bucket: &str, wd: &str, id: &str| {
            use atomcode_capabilities::session::{
                PresentationFile, SessionManager, SessionMeta, StorageOwner,
            };
            let manager = SessionManager::with_root(root.join(bucket));
            let lease = manager.acquire_lease(id).unwrap();
            let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
                atomcode_kernel::message::Message::user("fixture"),
            ]);
            let mut meta = SessionMeta::new(id, wd, 1);
            meta.owner = StorageOwner::Native;
            meta.message_count = 1;
            manager
                .commit_native_import(
                    &lease,
                    Some(&snapshot),
                    Some(&PresentationFile::default()),
                    &meta,
                )
                .unwrap();
        };
        let dup = "99999999-9999-4999-8999-999999999999";
        mk("1111111111111111", "/proj/one", dup);
        mk("2222222222222222", "/proj/two", dup);

        match resolve_session_in_root(root, dup) {
            Err(atomcode_capabilities::session::SessionStoreError::AmbiguousId {
                query,
                matches,
            }) => {
                assert_eq!(query, dup);
                assert_eq!(matches.len(), 2);
                let mut buckets: Vec<_> = matches
                    .iter()
                    .map(|location| location.project_bucket.as_str())
                    .collect();
                buckets.sort_unstable();
                assert_eq!(buckets, vec!["1111111111111111", "2222222222222222"]);
            }
            other => panic!("expected AmbiguousId, got {other:?}"),
        }
    }

    // 回归：/chat 跨工作区续聊。会话创建于工作区 B（桶 B），用户在工作区 A
    // 打开该会话并发送消息时，process_chat_request 必须先全局解析真实桶，
    // 加载 B 的历史，并把 turn 的 working_dir 重定向到 B，避免把新消息写进
    // 当前工作区 A 的桶造成同 ID 双份。
    #[test]
    fn chat_continuation_loads_session_from_other_bucket_and_redirects_working_dir() {
        let _home = ScopedChatHome::new();
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

        // Seed a native session in bucket B.
        {
            use atomcode_capabilities::session::{
                PresentationFile, SessionManager, SessionMeta, StorageOwner,
            };
            let manager = SessionManager::for_project(
                dir_b.path(),
                &atomcode_coding::config::product_dirs_from_env(),
            );
            let lease = manager.acquire_lease(id).unwrap();
            let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
                atomcode_kernel::message::Message::user("history from B"),
            ]);
            let mut meta = SessionMeta::new(id, dir_b.path().to_string_lossy(), 1);
            meta.owner = StorageOwner::Native;
            meta.message_count = 1;
            manager
                .commit_native_import(
                    &lease,
                    Some(&snapshot),
                    Some(&PresentationFile::default()),
                    &meta,
                )
                .unwrap();
        }

        // Continue from workspace A: bucket-scoped lookup misses, global resolve
        // finds the session in bucket B and redirects working dir to B's home.
        let ChatSessionResolution {
            session_id,
            initial_messages,
            is_new_session,
            effective_working_dir,
        } = resolve_chat_session(dir_a.path(), Some(id)).unwrap();
        assert_eq!(session_id, id);
        assert!(!is_new_session);
        assert_eq!(initial_messages.len(), 1);
        assert_eq!(effective_working_dir, dir_b.path());

        // Same-workspace continuation keeps the request working dir.
        let same = resolve_chat_session(dir_b.path(), Some(id)).unwrap();
        assert_eq!(same.session_id, id);
        assert_eq!(same.effective_working_dir, dir_b.path());

        // Fresh chat allocates a new session under the request working dir.
        let fresh = resolve_chat_session(dir_a.path(), None).unwrap();
        assert!(fresh.is_new_session);
        assert!(fresh.initial_messages.is_empty());
        assert_eq!(fresh.effective_working_dir, dir_a.path());

        // Unknown id → explicit error, not a silent fallback.
        let err = resolve_chat_session(dir_a.path(), Some("zzzzzzzz")).unwrap_err();
        assert!(err.to_string().contains("not found in project bucket"));
    }

    // 回归：/chat (HTTP) 路径上非致命提示作为独立的 `warning` 事件下发,而不是 error。
    // webui 的 /api/chat 消费 ChatEvent；旧实现把 Warning 当成 error-shaped 事件，
    // 被前端染成红色「[错误: …]」并塞进回复气泡。
    #[test]
    fn chat_warning_serializes_as_its_own_type_not_error() {
        let json = serde_json::to_string(&ChatEvent::Warning {
            message: "conversation compacted".into(),
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"type":"warning","message":"conversation compacted"}"#
        );
    }

    // #1842: /chat rebuilds the runtime per turn. Only genuine diagnostics
    // should surface, once per session until the diagnostic changes.
    #[tokio::test(flavor = "current_thread")]
    async fn chat_shows_each_startup_advisory_once_per_session_until_it_changes() {
        async fn run_turn(
            home: &ScopedChatHome,
            dir: &std::path::Path,
            session_id: &str,
            request_id: &str,
            message: &str,
        ) -> mpsc::UnboundedReceiver<ChatEvent> {
            let (main_url, _main_request, main_task) = spawn_openai_sse("turn done").await;
            let mut config = Config::with_default_provider("main");
            config
                .providers
                .insert("main".into(), test_provider("deepseek-v4-flash", main_url));
            config
                .save(&Config::default_path())
                .expect("save chat test config");

            let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel();
            let active_chats = ActiveChatRegistry::default();
            let admission = active_chats.admit(None, Some(request_id)).await.unwrap();
            let operation_id = admission.operation_id.clone();
            process_chat_request(
                ChatRequest {
                    isolated_workspace: None,
                    reasoning_effort: None,
                    message: message.into(),
                    working_dir: Some(dir.to_path_buf()),
                    provider: Some("main".into()),
                    session_id: Some(session_id.into()),
                    request_id: Some(request_id.into()),
                    images: Vec::new(),
                    approval_mode: Some(crate::approval_mode::ApprovalMode::Auto),
                    interactive_user_input: None,
                },
                event_tx,
                admission.cancellation,
                operation_id.clone(),
                active_chats.clone(),
                chat_test_telemetry(home),
                permission_bridge::PermissionResponders::new(),
                permission_bridge::UserInputResponders::new(),
                false,
                false,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
            )
            .await
            .expect("chat turn succeeds");
            active_chats.complete(&operation_id).await;
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), main_task)
                .await
                .expect("provider task finishes");

            event_rx
        }

        async fn warnings(
            receiver: mpsc::UnboundedReceiver<ChatEvent>,
            advisories: &live_api::StartupAdvisories,
        ) -> Vec<String> {
            chat_response_events(receiver, advisories)
                .filter_map(|event| {
                    futures::future::ready(match event {
                        ChatEvent::Warning { message } => Some(message),
                        _ => None,
                    })
                })
                .collect()
                .await
        }

        let home = ScopedChatHome::new();
        let dir = home._dir.path().join("project");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "agents rules").unwrap();
        std::fs::write(dir.join("CLAUDE.md"), "@AGENTS.md").unwrap();
        let id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

        // Seed a native session so every turn continues the SAME session id.
        {
            use atomcode_capabilities::session::{
                PresentationFile, SessionManager, SessionMeta, StorageOwner,
            };
            let manager = SessionManager::for_project(
                &dir,
                &atomcode_coding::config::product_dirs_from_env(),
            );
            let lease = manager.acquire_lease(id).unwrap();
            let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
                atomcode_kernel::message::Message::user("seed"),
            ]);
            let mut meta = SessionMeta::new(id, dir.to_string_lossy(), 1);
            meta.owner = StorageOwner::Native;
            meta.message_count = 1;
            manager
                .commit_native_import(
                    &lease,
                    Some(&snapshot),
                    Some(&PresentationFile::default()),
                    &meta,
                )
                .unwrap();
        }

        let advisories = live_api::StartupAdvisories::default();
        let normal = warnings(
            run_turn(&home, &dir, id, "chat-advisory-normal", "normal").await,
            &advisories,
        )
        .await;
        assert!(
            !normal.iter().any(|w| w.contains("AGENTS.md")),
            "{normal:?}"
        );

        std::fs::write(dir.join("AGENTS.md"), b"\xff").unwrap();
        // An unpolled response can be dropped before its queued warning reaches SSE.
        drop(run_turn(&home, &dir, id, "chat-advisory-abandoned", "abandoned").await);

        // The first consumed response still shows the startup advisory.
        let first = warnings(
            run_turn(&home, &dir, id, "chat-advisory-turn-1", "one").await,
            &advisories,
        )
        .await;
        assert_eq!(
            first.iter().filter(|w| w.contains("AGENTS.md")).count(),
            1,
            "first response must show the unreadable file once: {first:?}"
        );

        // 第 2 条输入：同一会话，同样的提示不再重复。
        let second = warnings(
            run_turn(&home, &dir, id, "chat-advisory-turn-2", "two").await,
            &advisories,
        )
        .await;
        assert!(
            !second.iter().any(|w| w.contains("AGENTS.md")),
            "second turn must not repeat the advisory: {second:?}"
        );

        // Another unreadable file must still produce a new diagnostic.
        std::fs::remove_file(dir.join("AGENTS.md")).unwrap();
        std::fs::write(dir.join("CLAUDE.md"), [0xff]).unwrap();
        let third = warnings(
            run_turn(&home, &dir, id, "chat-advisory-turn-3", "three").await,
            &advisories,
        )
        .await;
        assert!(
            third
                .iter()
                .any(|w| w.contains("CLAUDE.md") && w.contains("UTF-8")),
            "a changed instruction state must surface its new advisory: {third:?}"
        );
    }

    #[tokio::test]
    async fn chat_startup_advisories_are_scoped_to_the_project_and_ignore_live_warnings() {
        let advisories = live_api::StartupAdvisories::default();
        let (sender, receiver) = mpsc::unbounded_channel();
        for project_bucket in ["project-a", "project-a", "project-b"] {
            sender
                .send(ChatEvent::StartupAdvisory {
                    project_bucket: project_bucket.into(),
                    session_id: "same-session-id".into(),
                    message: "same warning".into(),
                })
                .unwrap();
        }
        sender
            .send(ChatEvent::Warning {
                message: "same warning".into(),
            })
            .unwrap();
        drop(sender);

        let events: Vec<_> = chat_response_events(receiver, &advisories).collect().await;
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|event| {
            matches!(event, ChatEvent::Warning { message } if message == "same warning")
        }));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn chat_preprocesses_images_before_submitting_to_a_text_only_model() {
        let home = ScopedChatHome::new();
        let (main_url, main_request, main_task) = spawn_openai_sse("main response").await;
        let (vl_url, vl_request, vl_task) = spawn_openai_sse("recognized screenshot text").await;

        let mut config = Config::with_default_provider("main");
        config
            .providers
            .insert("main".into(), test_provider("deepseek-v4-flash", main_url));
        config
            .providers
            .insert("vl".into(), test_provider("qwen3-vl-plus", vl_url));
        config.vision_preprocessor_provider = Some("vl".into());
        config
            .save(&Config::default_path())
            .expect("save chat test config");

        let telemetry = atomcode_telemetry::Telemetry::init(
            atomcode_telemetry::ResolvedConfig {
                state: atomcode_telemetry::TelemetryState::Disabled("test"),
                endpoint: String::new(),
                atomcode_dir: home._dir.path().to_path_buf(),
            },
            "test".into(),
        );
        let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
        let active_chats = ActiveChatRegistry::default();
        let admission = active_chats
            .admit(None, Some("chat-vl-regression"))
            .await
            .unwrap();
        let operation_id = admission.operation_id.clone();
        process_chat_request(
            ChatRequest {
                isolated_workspace: None,
                reasoning_effort: None,
                message: "explain this screenshot".into(),
                working_dir: Some(home._dir.path().to_path_buf()),
                provider: Some("main".into()),
                session_id: None,
                request_id: Some("chat-vl-regression".into()),
                images: vec![ImageInput {
                    media_type: "image/png".into(),
                    data: "aW1hZ2U=".into(),
                }],
                approval_mode: Some(crate::approval_mode::ApprovalMode::Auto),
                interactive_user_input: None,
            },
            event_tx,
            admission.cancellation,
            admission.operation_id,
            active_chats.clone(),
            telemetry,
            permission_bridge::PermissionResponders::new(),
            permission_bridge::UserInputResponders::new(),
            false,
            false,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await
        .expect("chat request succeeds");
        active_chats.complete(&operation_id).await;

        let vl_request = tokio::time::timeout(std::time::Duration::from_secs(2), vl_request)
            .await
            .expect("configured VL provider must be called")
            .expect("VL request captured");
        let main_request = tokio::time::timeout(std::time::Duration::from_secs(2), main_request)
            .await
            .expect("main provider must be called")
            .expect("main request captured");
        assert!(
            vl_request.contains("aW1hZ2U="),
            "VL request must carry the image"
        );
        assert!(
            main_request.contains("recognized screenshot text"),
            "main text-only provider must receive the VL description: {main_request}"
        );

        main_task.await.expect("main provider task");
        vl_task.await.expect("VL provider task");
    }

    /// `/chat` offers the MCP tools on its first — which is every — turn.
    ///
    /// Reported against v5.1.0: `/mcp/status` said connected, `/live` and
    /// `atomcode -p` offered `mcp__*`, and `/chat` never did, turn after turn.
    /// Each `/chat` request starts its own runtime and submitted at once, before
    /// its servers had connected. The fixture server takes a second to start, so
    /// without the wait the request below goes out with no MCP tool.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn chat_offers_the_mcp_tools_on_its_first_turn() {
        // Pin eager offering: the default deliberately defers schemas to mcp_search.
        check_chat_first_turn_mcp(Some(atomcode_config::config::McpToolSearchMode::Off)).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn chat_defers_mcp_schemas_to_discovery_by_default() {
        check_chat_first_turn_mcp(None).await;
    }

    #[cfg(unix)]
    async fn check_chat_first_turn_mcp(mode: Option<atomcode_config::config::McpToolSearchMode>) {
        let home = ScopedChatHome::new();
        let dir = home._dir.path().to_path_buf();
        let script = dir.join("mcp-server.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
sleep 1
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"t","version":"0"}}}\n' "$id" ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"echo back","inputSchema":{"type":"object","properties":{}}}]}}\n' "$id" ;;
    *'"id":'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        // User-level config: no project trust gate.
        std::fs::write(
            dir.join("mcp.json"),
            serde_json::json!({
                "mcpServers": { "t": { "command": "sh", "args": [script.to_string_lossy()] } }
            })
            .to_string(),
        )
        .unwrap();

        let (main_url, main_request, main_task) = spawn_openai_sse("done").await;
        let mut config = Config::with_default_provider("main");
        if let Some(mode) = mode {
            config.tools.mcp.tool_search = mode;
        }
        config
            .providers
            .insert("main".into(), test_provider("deepseek-v4-flash", main_url));
        config
            .save(&Config::default_path())
            .expect("save chat test config");

        let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
        let active_chats = ActiveChatRegistry::default();
        let admission = active_chats
            .admit(None, Some("chat-mcp-first-turn"))
            .await
            .unwrap();
        let operation_id = admission.operation_id.clone();
        process_chat_request(
            ChatRequest {
                isolated_workspace: None,
                reasoning_effort: None,
                message: "which tools do you have".into(),
                working_dir: Some(dir.clone()),
                provider: Some("main".into()),
                session_id: None,
                request_id: Some("chat-mcp-first-turn".into()),
                images: Vec::new(),
                approval_mode: Some(crate::approval_mode::ApprovalMode::Auto),
                interactive_user_input: None,
            },
            event_tx,
            admission.cancellation,
            admission.operation_id,
            active_chats.clone(),
            chat_test_telemetry(&home),
            permission_bridge::PermissionResponders::new(),
            permission_bridge::UserInputResponders::new(),
            false,
            false,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await
        .expect("chat request succeeds");
        active_chats.complete(&operation_id).await;

        let request = tokio::time::timeout(std::time::Duration::from_secs(10), main_request)
            .await
            .expect("the provider must be called")
            .expect("request captured");
        let (_, body) = request.split_once("\r\n\r\n").expect("HTTP request body");
        let body: serde_json::Value = serde_json::from_str(body).expect("provider JSON");
        let names = body["tools"]
            .as_array()
            .expect("offered tools")
            .iter()
            .filter_map(|tool| {
                tool.pointer("/function/name")
                    .and_then(serde_json::Value::as_str)
            })
            .collect::<Vec<_>>();
        if mode.is_some() {
            assert!(
                names.contains(&"mcp__t__echo"),
                "first eager /chat turn missing MCP tool: {names:?}"
            );
        } else {
            assert!(
                names.contains(&"mcp_search"),
                "first /chat turn missing MCP discovery: {names:?}"
            );
            assert!(
                !names.contains(&"mcp__t__echo"),
                "default mode must defer MCP schemas: {names:?}"
            );
        }
        main_task.await.expect("provider task");
    }

    /// A model that asks for `rm -rf` in its first `rounds` answers, then stops.
    async fn spawn_removing_model(rounds: usize) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let app = axum::Router::new().fallback(move |Json(body): Json<serde_json::Value>| {
            let asked = asked.clone();
            async move {
                // Naming the session is a request of its own, without tools.
                let round = if body["tools"].is_array() {
                    asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                } else {
                    usize::MAX
                };
                let (delta, finish) = if round < rounds {
                    let command = format!("mkdir -p d{round} && rm -rf d{round}");
                    (
                        serde_json::json!({"tool_calls": [{"index": 0, "id": format!("call-{round}"),
                            "type": "function", "function": {"name": "bash",
                            "arguments": serde_json::json!({"command": command}).to_string()}}]}),
                        "tool_calls",
                    )
                } else {
                    (serde_json::json!({"content": "done"}), "stop")
                };
                let chunk =
                    serde_json::json!({"choices": [{"delta": delta, "finish_reason": finish}]});
                (
                    [("content-type", "text/event-stream")],
                    format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                )
            }
        });
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), task)
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn independent_mode_only_switches_the_exact_running_chat_and_never_the_terminal() {
        use crate::approval_mode::ApprovalMode::{Auto, Build, Plan};
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let _mode_guard = live_api::ScopedApprovalModeForTest::new();
        let state = chat_test_state(&home);
        let mut config = Config::with_default_provider("main");
        config.providers.insert(
            "main".into(),
            test_provider("test", "http://127.0.0.1:1/v1".into()),
        );
        config.save(&Config::default_path()).unwrap();
        let start = || async {
            let mut cfg = live_api::chat_runtime_config(
                &config,
                "main",
                home._dir.path(),
                state.telemetry.clone(),
            );
            cfg.mcp = false;
            kernel_runtime::start_native_runtime(cfg).await.unwrap().0
        };
        let terminal = start().await;
        let chat = start().await;
        let terminal_id = terminal.handle.live_view().unwrap().session_id;
        let chat_id = chat.handle.live_view().unwrap().session_id;
        let binding = native_live::register_embedded_runtime(
            terminal_id.clone(),
            home._dir.path().to_path_buf(),
            "main".into(),
            "test".into(),
            atomcode_kernel::message::SessionSnapshot::new(Vec::new()),
            Arc::new(terminal.handle.clone()),
        )
        .unwrap();
        let app = Router::new()
            .route(
                "/approval_mode",
                get(live_api::approval_mode_get).post(live_api::approval_mode_set),
            )
            .route("/live/mode", post(live_api::live_mode))
            .with_state(state.clone());
        let call = |path: &'static str, data: Option<serde_json::Value>| {
            let app = app.clone();
            async move {
                let request = match data {
                    None => axum::http::Request::get(path).body(axum::body::Body::empty()),
                    Some(data) => axum::http::Request::post(path)
                        .header("Content-Type", "application/json")
                        .body(axum::body::Body::from(data.to_string())),
                }
                .unwrap();
                let response = app.oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = axum::body::to_bytes(response.into_body(), 8192)
                    .await
                    .unwrap();
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
            }
        };

        for session in [None, Some(&terminal_id), Some(&chat_id)] {
            let receipt = call(
                "/approval_mode",
                Some(serde_json::json!({
                    "independent":true, "session_id":session, "mode":"bypass", "persist":false
                })),
            )
            .await;
            assert_eq!(receipt["applied_to"], "next_chat", "{receipt}");
            assert_eq!(receipt["mode"], "bypass");
            assert_eq!(terminal.handle.mode().await.unwrap(), Build);
            assert_eq!(chat.handle.mode().await.unwrap(), Build);
            assert_eq!(live_current_approval_mode(), Build);
        }
        let admission = state
            .active_chats
            .admit(Some(&chat_id), Some("new-request"))
            .await
            .unwrap();
        let change = |session: &str, request: Option<&str>| {
            call(
                "/live/mode",
                Some(serde_json::json!({
                    "independent":true, "running":true, "session_id":session, "request_id":request,
                    "previous_mode":"build", "mode":"bypass"
                })),
            )
        };
        // An unbound handle cannot acknowledge a live change.
        assert_eq!(change(&chat_id, Some("new-request")).await["ok"], false);
        assert!(state
            .active_chats
            .mode_changes(&admission.operation_id)
            .await
            .borrow()
            .is_none());
        assert!(
            state
                .active_chats
                .bind_runtime(&admission.operation_id, &chat_id, chat.handle.clone())
                .await
        );
        for (session, request) in [
            (&chat_id, None),
            (&chat_id, Some("old-request")),
            (&terminal_id, Some("new-request")),
            (&chat_id, Some(chat_id.as_str())),
        ] {
            let receipt = change(session, request).await;
            assert_eq!(receipt["ok"], false, "{receipt}");
            assert_eq!(receipt["running_unchanged"][0], *session);
            assert_eq!(receipt["mode"], "build");
        }
        let fan_out = call(
            "/approval_mode",
            Some(serde_json::json!({
                "independent":true, "running_sessions":[chat_id], "mode":"bypass"
            })),
        )
        .await;
        assert_eq!(fan_out["ok"], true);
        assert_eq!(fan_out["applied_to"], "next_chat");
        assert_eq!(chat.handle.mode().await.unwrap(), Build);
        let receipt = change(&chat_id, Some("new-request")).await;
        assert_eq!(receipt["applied_to"], "running_chat", "{receipt}");
        assert_eq!(chat.handle.mode().await.unwrap(), Auto);
        assert_eq!(terminal.handle.mode().await.unwrap(), Build);
        assert_eq!(live_current_approval_mode(), Build);
        state.active_chats.complete(&admission.operation_id).await;
        assert_eq!(change(&chat_id, Some("new-request")).await["ok"], false);

        // Neither a late request from the previous turn nor a legacy caller
        // reusing its session id as a stop alias proves ownership of this turn.
        for request in ["replacement", chat_id.as_str()] {
            let replacement = state
                .active_chats
                .admit(Some(&chat_id), Some(request))
                .await
                .unwrap();
            assert!(
                state
                    .active_chats
                    .bind_runtime(&replacement.operation_id, &chat_id, chat.handle.clone())
                    .await
            );
            assert_eq!(change(&chat_id, Some("new-request")).await["ok"], false);
            assert_eq!(change(&chat_id, Some(&chat_id)).await["ok"], false);
            state.active_chats.complete(&replacement.operation_id).await;
        }

        let synced = call(
            "/approval_mode",
            Some(serde_json::json!({
                "session_id":terminal_id, "mode":"plan"
            })),
        )
        .await;
        assert_eq!(synced["applied_to"], "live", "{synced}");
        assert_eq!(terminal.handle.mode().await.unwrap(), Plan);
        assert_eq!(chat.handle.mode().await.unwrap(), Auto);
        assert_eq!(
            call("/approval_mode?independent=true", None).await["mode"],
            "build"
        );
        native_live::unregister_embedded_runtime(&binding).unwrap();
        terminal.handle.shutdown().await.unwrap();
        chat.handle.shutdown().await.unwrap();
    }

    /// Runs a turn of three removals, switching its mode when it first asks (and,
    /// with `at_start`, before its runtime exists). Returns what the client saw:
    /// requests, resolutions, results.
    async fn turn_switched_midway(
        started: crate::approval_mode::ApprovalMode,
        at_start: Option<crate::approval_mode::ApprovalMode>,
        on_first_request: Option<crate::approval_mode::ApprovalMode>,
        on_first_result: Option<crate::approval_mode::ApprovalMode>,
    ) -> Vec<String> {
        let home = ScopedChatHome::new();
        let (url, model) = spawn_removing_model(3).await;
        let mut config = Config::with_default_provider("main");
        config
            .providers
            .insert("main".into(), test_provider("deepseek-v4-flash", url));
        config.save(&Config::default_path()).unwrap();
        let project = tempfile::tempdir().unwrap();

        let (event_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let active_chats = ActiveChatRegistry::default();
        let admission = active_chats.admit(None, Some("turn")).await.unwrap();
        let operation_id = admission.operation_id.clone();
        if let Some(mode) = at_start {
            active_chats.set_running_mode("turn", mode).await.unwrap();
        }
        let routes = permission_bridge::PermissionResponders::new();
        let turn = process_chat_request(
            ChatRequest {
                isolated_workspace: None,
                reasoning_effort: None,
                message: "clean up".into(),
                working_dir: Some(project.path().to_path_buf()),
                provider: Some("main".into()),
                session_id: None,
                request_id: Some("turn".into()),
                images: Vec::new(),
                approval_mode: Some(started),
                interactive_user_input: None,
            },
            event_tx,
            admission.cancellation,
            admission.operation_id,
            active_chats.clone(),
            chat_test_telemetry(&home),
            routes.clone(),
            permission_bridge::UserInputResponders::new(),
            true,
            false,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let client = async {
            let mut seen = Vec::new();
            let (mut on_first_request, mut on_first_result) = (on_first_request, on_first_result);
            while let Some(event) = events.recv().await {
                match event {
                    ChatEvent::PermissionRequest {
                        session_id,
                        approval_id,
                        call_id,
                        ..
                    } => {
                        seen.push(format!("ask {call_id}"));
                        if let Some(mode) = on_first_request.take() {
                            assert_eq!(routes.outstanding_count(), 1);
                            active_chats.set_running_mode("turn", mode).await.unwrap();
                        } else {
                            assert!(routes.deliver(
                                &session_id,
                                permission_bridge::ChatPermission {
                                    call_id: Some(call_id),
                                    approval_id,
                                    ..atomcode_capabilities::tools::PermissionDecision::AllowOnce
                                        .into()
                                }
                            ));
                        }
                    }
                    ChatEvent::PermissionResolved { call_id, .. } => {
                        seen.push(format!("resolved {call_id}"));
                        assert_eq!(routes.outstanding_count(), 0);
                    }
                    ChatEvent::ToolCallResult { id, success, .. } => {
                        seen.push(format!("ran {id} {success}"));
                        if let Some(mode) = on_first_result.take() {
                            active_chats.set_running_mode("turn", mode).await.unwrap();
                        }
                    }
                    ChatEvent::Error { message } => panic!("turn failed: {message}"),
                    _ => {}
                }
            }
            seen
        };
        let (result, seen) = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            futures::future::join(turn, client),
        )
        .await
        .expect("the turn ends");
        result.unwrap();
        active_chats.complete(&operation_id).await;
        model.abort();
        seen
    }

    #[tokio::test(flavor = "current_thread")]
    async fn switching_to_auto_answers_the_open_approval_and_asks_no_more() {
        use crate::approval_mode::ApprovalMode::{Auto, Build};
        assert_eq!(
            turn_switched_midway(Build, None, Some(Auto), None).await,
            [
                "ask call-0",
                "resolved call-0",
                "ran call-0 true",
                "ran call-1 true",
                "ran call-2 true"
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_mode_chosen_while_the_turn_starts_is_the_one_it_runs_under() {
        use crate::approval_mode::ApprovalMode::{Auto, Build};
        assert_eq!(
            turn_switched_midway(Build, Some(Auto), None, None).await,
            ["ran call-0 true", "ran call-1 true", "ran call-2 true"]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaving_auto_midway_asks_again() {
        use crate::approval_mode::ApprovalMode::{Auto, Build};
        let seen = turn_switched_midway(Auto, None, None, Some(Build)).await;
        assert_eq!(seen[0], "ran call-0 true");
        assert!(seen.contains(&"ask call-2".to_string()), "{seen:?}");
        assert_eq!(seen.last().unwrap(), "ran call-2 true");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn webui_relay_start_requires_auth_and_json_before_calling_the_host() {
        use tower::ServiceExt;
        let home = ScopedChatHome::new();
        let mut state = chat_test_state(&home);
        state.enforce_token = true;
        let token = state.webui_tokens.mint();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        let task = tokio::spawn(std::future::pending::<()>());
        let (shutdown, _) = watch::channel(false);
        *WEBUI.lock().unwrap() = Some(WebuiHandle {
            tokens: state.webui_tokens.clone(),
            port: state.bind_port,
            host: state.bind_host.clone(),
            abort: task.abort_handle(),
            shutdown,
            relay_url: None,
            relay_error: None,
            relay_starter: Some(Arc::new(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async {
                    Ok("https://relay.example/webui/#relay=dummy&token=dummy".into())
                })
            })),
        });
        check_relay_chat_origin(&state, &token).await;
        let cookie = format!("{}={token}", state.webui_cookie_name);
        let app = axum::Router::new()
            .route("/tunnel/start", post(start_webui_relay))
            .route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_token::require_webui_token,
            ))
            .with_state(state);
        for (authorization, content_type, body, expected) in [
            (false, "application/json", "{}", StatusCode::UNAUTHORIZED),
            (true, "text/plain", "{}", StatusCode::UNSUPPORTED_MEDIA_TYPE),
            (
                true,
                "application/json",
                r#"{"endpoint":"https://attacker.example"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let mut request = axum::http::Request::builder()
                .method("POST")
                .uri("/tunnel/start")
                .header("content-type", content_type);
            if authorization {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            let response = app
                .clone()
                .oneshot(request.body(axum::body::Body::from(body)).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        }
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/tunnel/start")
                    .header("content-type", "application/json")
                    .header("cookie", cookie)
                    .body(axum::body::Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            json["url"],
            "https://relay.example/webui/#relay=dummy&token=dummy"
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        WEBUI.lock().unwrap().take();
        task.abort();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn webui_relay_start_reports_an_unsupported_host() {
        let home = ScopedChatHome::new();
        let result = start_webui_relay(
            State(chat_test_state(&home)),
            Json(StartWebuiRelayRequest {}),
        )
        .await;
        assert_eq!(result.unwrap_err().0, StatusCode::NOT_IMPLEMENTED);
    }

    // 回归：限流事件必须作为独立的 `rate_limited` ChatEvent 下发（非 error/warning），
    // 携带 reset_at_display/reset_label/secs_until_reset，供 webui 渲染倒计时提示。
    #[test]
    fn chat_rate_limited_serializes_as_its_own_type() {
        let json = serde_json::to_string(&ChatEvent::RateLimited {
            reset_at_display: "18:09".into(),
            reset_label: "5h".into(),
            secs_until_reset: Some(7200),
            auto_resuming: false,
            server_message: None,
        })
        .unwrap();
        // auto_resuming=false serializes as false (not omitted, since serde(default) only affects deserialization)
        assert!(
            json.contains(r#""type":"rate_limited""#),
            "wrong type: {json}"
        );
        assert!(json.contains(r#""reset_at_display":"18:09""#), "{json}");
        assert!(json.contains(r#""reset_label":"5h""#), "{json}");
        assert!(json.contains(r#""secs_until_reset":7200"#), "{json}");
        assert!(json.contains(r#""auto_resuming":false"#), "{json}");
    }

    #[test]
    fn message_info_counts_the_lines_a_history_edit_changed() {
        use atomcode_kernel::message::Message;

        let edit = "Edited src/a.vue (1 replacement)\n--- a\n+++ b\n@@ -1,3 +1,4 @@\n keep\n-old\n+new\n+more\n keep";
        let info = MessageInfo::from_kernel(&Message::tool_result("e1", edit, false));
        let result = info.tool_result.expect("a tool message has a result");
        // The summary is the first line only; the counts are what survive of the diff.
        assert_eq!(result.summary, "Edited src/a.vue (1 replacement)");
        let stats = result.diff_stats.expect("an edit result is counted");
        assert_eq!(
            (stats.additions, stats.deletions, stats.partial),
            (2, 1, false)
        );

        let failed = MessageInfo::from_kernel(&Message::tool_result("e2", edit, true));
        assert!(failed.tool_result.unwrap().diff_stats.is_none());
        let plain = MessageInfo::from_kernel(&Message::tool_result("b1", "ok", false));
        assert!(plain.tool_result.unwrap().diff_stats.is_none());
    }

    #[test]
    fn message_info_user_text_with_vl_marker_renders_missing_image_placeholder() {
        use atomcode_kernel::message::Message;

        use atomcode_i18n::product::{t_with, Locale};

        for locale in [Locale::En, Locale::ZhCn] {
            for marker in [
                t_with(
                    locale,
                    Msg::VisionRecognised {
                        model: "Qwen3-VL",
                        text: "a cat",
                    },
                ),
                t_with(locale, Msg::VisionFailed),
            ] {
                let msg = Message::user(format!("识别图片内容\n\n{marker}"));
                let info = MessageInfo::from_kernel(&msg);
                assert_eq!(info.content, "识别图片内容", "{marker}");
                assert!(matches!(
                    info.images.as_deref(),
                    Some([ImageData { missing: true, .. }])
                ));
            }
        }
    }

    #[test]
    fn retained_history_has_the_same_original_text_on_live_and_disk_display_paths() {
        use atomcode_kernel::message::{
            Message, COMPACTION_RETAINED_FRAMING, COMPACTION_RETAINED_MODEL_ORIGIN,
            COMPACTION_RETAINED_ORIGIN,
        };
        let mut original = Message::user("old task");
        original.internal_origin = Some(COMPACTION_RETAINED_ORIGIN.into());
        let mut model = original.clone();
        model.text.insert_str(0, COMPACTION_RETAINED_FRAMING);
        model.internal_origin = Some(COMPACTION_RETAINED_MODEL_ORIGIN.into());
        for message in [&original, &model] {
            let shown = MessageInfo::from_kernel(message);
            assert_eq!(shown.content, "old task");
            assert_eq!(
                shown.internal_origin.as_deref(),
                Some(COMPACTION_RETAINED_ORIGIN)
            );
            assert!(!shown.synthetic);
        }
        // A human may literally quote the framing; raw display must preserve it.
        original.text = COMPACTION_RETAINED_FRAMING.into();
        assert_eq!(
            MessageInfo::from_kernel(&original).content,
            COMPACTION_RETAINED_FRAMING
        );
    }

    #[test]
    fn message_info_preserves_synthetic_user_flag() {
        use atomcode_kernel::message::Message;

        let msg = Message::synthetic_user("internal reminder");
        let info = MessageInfo::from_kernel(&msg);

        assert_eq!(info.role, "user");
        assert!(
            info.synthetic,
            "daemon API must expose synthetic provenance"
        );
    }

    #[test]
    fn message_info_preserves_internal_origin() {
        use atomcode_kernel::message::Message;

        let mut msg = Message::assistant("hidden", Vec::new());
        msg.internal_origin = Some("verify_cadence".to_string());
        let info = MessageInfo::from_kernel(&msg);

        assert_eq!(info.internal_origin.as_deref(), Some("verify_cadence"));
    }

    #[test]
    fn message_info_normalizes_legacy_user_interruption_without_exposing_text() {
        use atomcode_kernel::message::{Message, USER_INTERRUPTION_ORIGIN};

        let msg = Message::synthetic_user(
            "[The previous response was interrupted by the user before completing. Reconsider.]",
        );
        let info = MessageInfo::from_kernel(&msg);

        assert!(info.content.is_empty());
        assert!(info.synthetic);
        assert_eq!(
            info.internal_origin.as_deref(),
            Some(USER_INTERRUPTION_ORIGIN)
        );
    }

    #[test]
    fn artifact_detector_does_not_repeat_full_code_block_content_on_close() {
        let mut detector = ArtifactDetector::new();
        assert!(matches!(
            detector.process("```typescript\n").as_slice(),
            [ChatEvent::ArtifactStart { .. }]
        ));

        let first_delta = detector.process("export const value = 1;\n");
        assert!(matches!(
            first_delta.as_slice(),
            [ChatEvent::ArtifactContent { content, .. }] if content == "export const value = 1;\n"
        ));

        let close_events = detector.process("```");
        assert!(matches!(
            close_events.as_slice(),
            [ChatEvent::ArtifactEnd { .. }]
        ));
    }

    /// Text and code as a client puts them back together, however it was cut.
    fn detected(chunks: &[&str]) -> String {
        let mut detector = ArtifactDetector::new();
        let mut events: Vec<_> = chunks.iter().flat_map(|c| detector.process(c)).collect();
        events.extend(detector.flush());
        events.extend(detector.finish());
        events
            .into_iter()
            .map(|event| match event {
                ChatEvent::TextDelta { content } | ChatEvent::ArtifactContent { content, .. } => {
                    content
                }
                ChatEvent::ArtifactStart { language, .. } => {
                    format!("<{}>", language.unwrap_or_default())
                }
                ChatEvent::ArtifactEnd { .. } => "</>".into(),
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    #[test]
    fn artifact_detector_reads_a_fence_the_model_split_anywhere() {
        let whole = "前文 `x`\n```python\nprint(1)\n```\n后文";
        let expected = "前文 `x`\n<python>print(1)\n</>后文";
        assert_eq!(detected(&[whole]), expected);
        for (cut, _) in whole.char_indices() {
            let (head, tail) = whole.split_at(cut);
            assert_eq!(detected(&[head, tail]), expected, "cut at {cut}");
        }
        let single: Vec<String> = whole.chars().map(String::from).collect();
        let single: Vec<&str> = single.iter().map(String::as_str).collect();
        assert_eq!(detected(&single), expected);
    }

    #[test]
    fn artifact_detector_keeps_backticks_inside_a_line_as_text() {
        assert_eq!(detected(&["use ", "```", " here"]), "use ``` here");
        assert_eq!(detected(&["`", "code", "` ends"]), "`code` ends");
        assert_eq!(detected(&["  ", "indented"]), "  indented");
    }

    #[test]
    fn a_finished_turn_reports_its_number_in_the_session() {
        let mut snapshot = atomcode_kernel::message::SessionSnapshot::new(Vec::new());
        assert_eq!(session_turn_id(&snapshot, 7), 7);
        snapshot.turn_counter = 3;
        assert_eq!(session_turn_id(&snapshot, 1), 3);
    }

    #[test]
    fn artifact_detector_splits_fenced_code_when_delta_contains_surrounding_text() {
        let mut detector = ArtifactDetector::new();
        let events = detector.process("验证：\n```rust\n#[test]\nfn renders_code() {}\n```\n完成");

        assert_eq!(events.len(), 5, "{events:?}");
        assert!(matches!(
            &events[0],
            ChatEvent::TextDelta { content } if content == "验证：\n"
        ));
        assert!(matches!(
            &events[1],
            ChatEvent::ArtifactStart { artifact_type, language, title, .. }
                if artifact_type == "code"
                    && language.as_deref() == Some("rust")
                    && title.as_deref() == Some("rust")
        ));
        assert!(matches!(
            &events[2],
            ChatEvent::ArtifactContent { content, .. }
                if content == "#[test]\nfn renders_code() {}\n"
        ));
        assert!(matches!(&events[3], ChatEvent::ArtifactEnd { .. }));
        assert!(matches!(
            &events[4],
            ChatEvent::TextDelta { content } if content == "完成"
        ));
    }

    #[test]
    fn first_query_value_extracts_token() {
        assert_eq!(first_query_value("token=abc", "token"), Some("abc".into()));
        assert_eq!(
            first_query_value("session=Y&token=abc&sync=1", "token"),
            Some("abc".into())
        );
        assert_eq!(first_query_value("session=Y", "token"), None);
        assert_eq!(first_query_value("", "token"), None);
        // A bare key with no `=` is not a value.
        assert_eq!(first_query_value("token", "token"), None);
    }

    #[test]
    fn strip_query_key_preserves_other_params() {
        assert_eq!(strip_query_key("token=abc", "token"), "");
        assert_eq!(strip_query_key("token=abc&session=Y", "token"), "session=Y");
        assert_eq!(
            strip_query_key("session=Y&token=abc&sync=1", "token"),
            "session=Y&sync=1"
        );
        assert_eq!(strip_query_key("session=Y", "token"), "session=Y");
    }

    /// Whether CORS reflects `origin` for a request addressed to `host`.
    fn origin_is_allowed(origin: &str, host: Option<&str>) -> bool {
        let origin = HeaderValue::from_str(origin).unwrap();
        let mut builder = axum::http::Request::builder();
        if let Some(host) = host {
            builder = builder.header(header::HOST, host);
        }
        let (parts, _) = builder.body(()).unwrap().into_parts();
        is_loopback_origin(&origin, &parts)
    }

    #[test]
    fn cors_reflects_only_the_servers_own_origin() {
        // The page the daemon served itself (port included).
        assert!(origin_is_allowed(
            "http://127.0.0.1:8787",
            Some("127.0.0.1:8787")
        ));
        assert!(origin_is_allowed(
            "http://localhost:8787",
            Some("localhost:8787")
        ));
        assert!(origin_is_allowed("http://[::1]:8787", Some("[::1]:8787")));
        assert!(origin_is_allowed("http://localhost", Some("localhost:80")));
        // Another local app on another port is a different origin — and
        // SameSite=Strict still sends the cookie there, so it must not be
        // reflected either.
        assert!(!origin_is_allowed(
            "http://127.0.0.1:9999",
            Some("127.0.0.1:8787")
        ));
        assert!(!origin_is_allowed(
            "http://localhost:9999",
            Some("127.0.0.1:8787")
        ));
        assert!(!origin_is_allowed(
            "https://localhost:8443",
            Some("localhost")
        ));
        // Off-device hosts keep the old allowance: a same-origin page reached
        // through a tunnel needs no CORS, and the relay keeps working.
        assert!(origin_is_allowed(
            "http://127.0.0.1:3000",
            Some("abc.trycloudflare.com")
        ));
        assert!(!origin_is_allowed(
            "https://evil.test",
            Some("abc.trycloudflare.com")
        ));
        // No Host: not a browser request; classify by the origin alone.
        assert!(origin_is_allowed("http://127.0.0.1:3000", None));
        // Opaque / malformed origins are never reflected.
        assert!(!origin_is_allowed("null", Some("127.0.0.1:8787")));
    }

    #[test]
    fn webui_relay_identity_survives_new_tokens_but_not_tunnel_replacement() {
        let first = webui_relay_identity("https://relay.example/webui/#relay=a&token=first");
        assert!(first.is_some());
        assert_eq!(
            first,
            webui_relay_identity("https://relay.example/webui/?sync=1#relay=a&token=second")
        );
        assert_ne!(
            first,
            webui_relay_identity("https://relay.example/webui/#relay=b&token=first")
        );
        assert_ne!(
            first,
            webui_relay_identity("https://other.example/webui/#relay=a&token=first")
        );
        assert!(webui_relay_identity("https://relay.example/webui/").is_none());
    }

    // Reuse the running WebUI fixture above so tests never compete for WEBUI.
    async fn check_relay_chat_origin(state: &AppState, token: &str) {
        use tower::ServiceExt;
        let target = WebuiRelayTarget {
            port: state.bind_port,
            endpoint: format!("http://127.0.0.1:{}", state.bind_port),
            token: token.into(),
        };
        let app = Router::new()
            .route("/chat", post(|| async { StatusCode::OK }))
            .route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_token::require_webui_token,
            ))
            .route_layer(axum::middleware::from_fn_with_state(
                OriginGuard::for_server(state),
                same_origin_guard,
            ));
        let request = |origin: &str, bearer: Option<&str>| {
            let mut req = axum::http::Request::post("/chat")
                .header(header::HOST, format!("127.0.0.1:{}", state.bind_port))
                .header(header::ORIGIN, origin)
                .header(
                    header::COOKIE,
                    format!("{}={token}", state.webui_cookie_name),
                );
            if let Some(value) = bearer {
                req = req.header(header::AUTHORIZATION, format!("Bearer {value}"));
            }
            app.clone()
                .oneshot(req.body(axum::body::Body::empty()).unwrap())
        };
        let origin = "https://relay.example";
        set_webui_relay_access(
            &target,
            Some(format!("{origin}/webui/#relay=route&token=dummy")),
            None,
        );
        for (source, bearer, expected) in [
            (origin, Some(token), StatusCode::OK),
            (origin, None, StatusCode::FORBIDDEN),
            (origin, Some("invalid"), StatusCode::UNAUTHORIZED),
            (
                "https://relay.example.evil.test",
                Some(token),
                StatusCode::FORBIDDEN,
            ),
            ("http://relay.example", Some(token), StatusCode::FORBIDDEN),
            (
                "https://relay.example:8443",
                Some(token),
                StatusCode::FORBIDDEN,
            ),
            ("null", Some(token), StatusCode::FORBIDDEN),
        ] {
            assert_eq!(
                request(source, bearer).await.unwrap().status(),
                expected,
                "{source}"
            );
        }
        let host = format!("127.0.0.1:{}", state.bind_port);
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            "x-atomcode-daemon-authorization",
            format!("Bearer {token}").parse().unwrap(),
        );
        let server = RelayGuard::for_server(state).unwrap();
        assert!(active_relay_request(Some(&server), origin, &host, &headers));
        assert!(!active_relay_request(None, origin, &host, &headers));
        assert!(!active_relay_request(
            Some(&server),
            origin,
            "127.0.0.1:1",
            &headers
        ));
        let other = RelayGuard {
            port: server.port,
            tokens: auth_token::WebuiTokenStore::new(),
        };
        assert!(!active_relay_request(Some(&other), origin, &host, &headers));

        let duplicate = axum::http::Request::post("/chat")
            .header(header::HOST, &host)
            .header(header::ORIGIN, format!("http://{host}"))
            .header(header::ORIGIN, origin)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(duplicate).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        clear_webui_relay_access();
        assert_eq!(
            request(origin, Some(token)).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }

    /// A page whose own name was made to resolve to this machine is same-origin to
    /// the browser. Where no token is asked for, its `Host` gives it away.
    #[tokio::test]
    async fn a_server_without_a_token_answers_only_to_this_machine_s_names() {
        use tower::ServiceExt as _;

        let app = |loopback_only| {
            Router::new()
                .route("/write", post(|| async { "ok" }).get(|| async { "ok" }))
                .layer(axum::middleware::from_fn_with_state(
                    OriginGuard {
                        relay: None,
                        loopback_only,
                    },
                    same_origin_guard,
                ))
        };
        let status = |loopback_only, method, host: &'static str| async move {
            let request = axum::http::Request::builder()
                .method(method)
                .uri("/write")
                .header(header::HOST, host)
                .header(header::ORIGIN, format!("http://{host}"))
                .body(axum::body::Body::empty())
                .unwrap();
            app(loopback_only).oneshot(request).await.unwrap().status()
        };
        for method in ["GET", "POST"] {
            for host in ["127.0.0.1:13458", "localhost:13458", "[::1]:13458"] {
                assert_eq!(status(true, method, host).await, StatusCode::OK, "{host}");
            }
            for host in ["evil.example:13458", "127.0.0.1.evil.example:13458", ""] {
                assert_eq!(
                    status(true, method, host).await,
                    StatusCode::FORBIDDEN,
                    "{host}"
                );
            }
            assert_eq!(
                status(false, method, "dev.example:13458").await,
                StatusCode::OK
            );
        }
    }

    #[tokio::test]
    async fn same_origin_guard_refuses_a_foreign_origin() {
        use tower::ServiceExt as _;

        async fn ok() -> &'static str {
            "ok"
        }
        let app = Router::new()
            .route("/write", axum::routing::get(ok).post(ok))
            .layer(axum::middleware::from_fn_with_state(
                OriginGuard::default(),
                same_origin_guard,
            ));
        let request = |method: &'static str, origin: Option<&'static str>, host: &'static str| {
            let mut builder = axum::http::Request::builder()
                .method(method)
                .uri("/write")
                .header(header::HOST, host);
            if let Some(origin) = origin {
                builder = builder.header(header::ORIGIN, origin);
            }
            builder.body(axum::body::Body::empty()).unwrap()
        };

        // Its own origin: allowed.
        let response = app
            .clone()
            .oneshot(request(
                "POST",
                Some("http://127.0.0.1:8787"),
                "127.0.0.1:8787",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let mut malformed = request("POST", None, "127.0.0.1:8787");
        malformed
            .headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_bytes(&[0xff]).unwrap());
        assert_eq!(
            app.clone().oneshot(malformed).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        for (uri, host) in [
            ("http://127.0.0.1:8787/write", None),
            ("http://remote.example/write", Some("127.0.0.1:8787")),
        ] {
            let mut req =
                axum::http::Request::post(uri).header(header::ORIGIN, "https://foreign.example");
            if let Some(host) = host {
                req = req.header(header::HOST, host);
            }
            let req = req.body(axum::body::Body::empty()).unwrap();
            assert_eq!(
                app.clone().oneshot(req).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }

        // Another loopback port: the preflight would pass, so the effect has to
        // be refused here.
        let response = app
            .clone()
            .oneshot(request(
                "POST",
                Some("http://127.0.0.1:9999"),
                "127.0.0.1:8787",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        // A GET that names a foreign Origin is refused too: some GETs have side
        // effects of their own, and CORS only decides what may be read.
        let response = app
            .clone()
            .oneshot(request(
                "GET",
                Some("http://127.0.0.1:9999"),
                "127.0.0.1:8787",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        // The GETs browsers send same-origin carry no `Origin` at all, and
        // programmatic clients send none — those still pass.
        let response = app
            .clone()
            .oneshot(request("GET", None, "127.0.0.1:8787"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Non-browser clients send no Origin and are unaffected.
        let response = app
            .clone()
            .oneshot(request("POST", None, "127.0.0.1:8787"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn initial_workdir_override_wins_over_config_default() {
        // `atomcode webui` launch dir (override) must beat a stale config default.
        let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let resolved = resolve_initial_working_dir(
            Some(here.clone()),
            Some(PathBuf::from("/tmp")),
            PathBuf::from("/nonexistent_atomcode_cwd"),
        );
        assert_eq!(resolved, here);
    }

    #[test]
    fn initial_workdir_falls_back_to_config_then_cwd() {
        let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        // No override → existing config default wins.
        assert_eq!(
            resolve_initial_working_dir(None, Some(here.clone()), PathBuf::from("/x")),
            here
        );
        // No override, nonexistent config default → cwd.
        assert_eq!(
            resolve_initial_working_dir(
                None,
                Some(PathBuf::from("/nonexistent_atomcode_default")),
                here.clone()
            ),
            here
        );
    }

    #[test]
    fn initial_workdir_ignores_nonexistent_override() {
        // A bogus override is skipped, falling through to the config default.
        let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let resolved = resolve_initial_working_dir(
            Some(PathBuf::from("/nonexistent_atomcode_override")),
            Some(here.clone()),
            PathBuf::from("/x"),
        );
        assert_eq!(resolved, here);
    }

    #[test]
    fn initial_workdir_prefers_shared_tui_over_process_cwd() {
        // A shared TUI runtime's dir (registered before the server starts) wins over the
        // caller's process-cwd override, so the webui project state (footer + session
        // list) seeds from the user's actual TUI directory. Both must exist for
        // resolve_initial_working_dir to accept them, so use real dirs.
        let embedded = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let process_cwd = std::env::temp_dir();
        // Mirrors init_project_state's precedence: embedded.or(override).
        let resolved = resolve_initial_working_dir(
            Some(embedded.clone()).or(Some(process_cwd.clone())),
            None,
            PathBuf::from("/x"),
        );
        assert_eq!(resolved, embedded);
    }

    #[test]
    fn legacy_image_sets_do_not_shift_onto_older_tui_messages_that_never_saved_images() {
        let mut messages = vec![
            MessageInfo::from_kernel(&atomcode_kernel::message::Message::user(
                "old\n\n[图片内容（由 vl 识别）]\nold caption",
            )),
            MessageInfo::from_kernel(&atomcode_kernel::message::Message::user(
                "new\n\n[图片内容（由 vl 识别）]\nnew caption",
            )),
        ];
        attach_image_sets(
            &mut messages,
            vec![vec![ImageData {
                media_type: "image/png".into(),
                data: "new-picture".into(),
                missing: false,
            }]],
        );
        assert!(messages
            .iter()
            .all(|message| message.images.as_ref().unwrap()[0].missing));
    }

    #[test]
    fn attach_image_sets_replaces_placeholders_in_order_only() {
        fn msg(role: &str, images: Option<Vec<ImageData>>) -> MessageInfo {
            MessageInfo {
                source_seq: None,
                turn_id: None,
                task_spec_pinned: false,
                reasoning: None,
                role: role.into(),
                content: String::new(),
                synthetic: false,
                internal_origin: None,
                tool_calls: None,
                tool_result: None,
                artifacts: None,
                images,
                created_at: None,
            }
        }
        let real = |tag: &str| ImageData {
            media_type: "image/png".into(),
            data: tag.into(),
            missing: false,
        };
        // Two VL-preprocessed user messages (placeholders), an assistant, and a real
        // (vision-model) image message that must NOT be touched.
        let mut messages = vec![
            msg("user", Some(vec![ImageData::missing_placeholder()])),
            msg("assistant", None),
            msg("user", Some(vec![ImageData::missing_placeholder()])),
            msg("user", Some(vec![real("keep-me")])),
        ];
        attach_image_sets(&mut messages, vec![vec![real("A")], vec![real("B")]]);

        assert_eq!(
            messages[0].images.as_ref().unwrap()[0].data,
            "A",
            "1st placeholder → 1st set"
        );
        assert!(messages[1].images.is_none(), "assistant untouched");
        assert_eq!(
            messages[2].images.as_ref().unwrap()[0].data,
            "B",
            "2nd placeholder → 2nd set"
        );
        assert_eq!(
            messages[3].images.as_ref().unwrap()[0].data,
            "keep-me",
            "a real image is never overwritten"
        );
    }

    #[test]
    fn list_files_returns_files_skips_dirs_and_hidden() {
        let tmp = std::env::temp_dir().join(format!("atomcode_list_files_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("b.txt"), b"x").unwrap();
        std::fs::write(tmp.join("a.txt"), b"x").unwrap();
        std::fs::write(tmp.join(".hidden"), b"x").unwrap();
        std::fs::create_dir_all(tmp.join("subdir")).unwrap();

        let files = list_files(&tmp).unwrap();
        assert_eq!(files, vec!["a.txt".to_string(), "b.txt".to_string()]);
        // 目录不混入文件列表，但仍出现在 list_subdirs。
        assert!(list_subdirs(&tmp).unwrap().contains(&"subdir".to_string()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    // `/fs/search` core: a `@`-mention token must resolve to cross-level,
    // gitignore-aware matches (the fuzzy behavior the webui was missing), shaped
    // as `{path, is_dir}` relative to the search dir. Mirrors the CLI popup.
    #[test]
    fn search_at_mention_finds_cross_level_and_skips_gitignored() {
        let tmp = std::env::temp_dir().join(format!("atomcode_fs_search_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let deep = tmp.join("src/main/java/cn");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("ApplyStockController.java"), b"x").unwrap();
        std::fs::write(tmp.join(".gitignore"), b"target/\n").unwrap();
        std::fs::create_dir_all(tmp.join("target")).unwrap();
        std::fs::write(tmp.join("target/ApplyStockGenerated.java"), b"x").unwrap();

        let matches = search_at_mention(&tmp, "applystock");
        let paths: Vec<String> = matches
            .iter()
            .map(|m| m["path"].as_str().unwrap_or_default().to_string())
            .collect();
        assert!(
            paths
                .iter()
                .any(|p| p.ends_with("ApplyStockController.java")),
            "must find the deep controller across levels: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.contains("target/")),
            "gitignored match must be excluded: {paths:?}"
        );
        // is_dir is carried through so the webui can keep drilling into a dir hit.
        assert!(matches.iter().all(|m| m["is_dir"].is_boolean()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn daemon_bind_failure_message_is_actionable_on_addr_in_use() {
        // Port collision (the JetBrains/VSCode-on-13456 case): name the likely cause,
        // the fix (`--port`), and how to tell whether the daemon actually started.
        let busy = std::io::Error::new(std::io::ErrorKind::AddrInUse, "address already in use");
        let m = daemon_bind_failure_message("127.0.0.1:13456", 13456, &busy);
        assert!(
            m.contains("already in use, so"),
            "must say the port is occupied: {m}"
        );
        assert!(m.contains("--port"), "must suggest --port: {m}");
        assert!(m.contains("13456"), "must name the conflicting port: {m}");
        assert!(
            m.contains("daemon-13456.json"),
            "must point at the token file to verify startup: {m}"
        );

        // A non-collision error (perms, bad address) can't be fixed by changing the
        // port, so it keeps the plain form — no misleading --port advice.
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        let plain = daemon_bind_failure_message("0.0.0.0:80", 80, &denied);
        assert!(
            plain.starts_with("Fatal: failed to bind"),
            "plain form: {plain}"
        );
        assert!(
            !plain.contains("--port"),
            "no port advice for non-collision: {plain}"
        );
    }

    #[tokio::test]
    async fn bind_scanning_returns_a_free_port() {
        // start_port=0 → OS assigns; actual port is filled from local_addr (non-zero).
        let (listener, port) = bind_scanning("127.0.0.1", 0, 1).await.unwrap();
        assert_ne!(port, 0);
        assert_eq!(listener.local_addr().unwrap().port(), port);
    }

    #[tokio::test]
    async fn bind_scanning_skips_unavailable_windows_ports_within_the_window() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let actual_port = listener.local_addr().unwrap().port();
        let mut available = Some(listener);
        let mut attempts = Vec::new();
        let (_, port) = bind_scanning_with("127.0.0.1", 13457, 100, true, false, |addr| {
            attempts.push(addr.clone());
            std::future::ready(if addr == "127.0.0.1:13517" {
                Ok(available.take().unwrap())
            } else {
                Err(std::io::Error::from_raw_os_error(10013))
            })
        })
        .await
        .unwrap();
        assert_eq!(port, actual_port);
        assert_eq!(
            attempts,
            (13457..=13517)
                .map(|port| format!("127.0.0.1:{port}"))
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn bind_scanning_keeps_the_reserved_port_hint_when_attempts_run_out() {
        for (start, limit, expected) in [(13457, 3, 3), (65534, 100, 2)] {
            let mut attempts = 0;
            let error = bind_scanning_with("127.0.0.1", start, limit, true, false, |_| {
                attempts += 1;
                std::future::ready(Err(std::io::Error::from_raw_os_error(10013)))
            })
            .await
            .unwrap_err();
            assert_eq!(attempts, expected);
            assert!(bind_failure_hint(&error, true).contains("reserved by Windows"));
            assert!(format!("{error:#}").contains("10013"));
        }
    }

    #[tokio::test]
    async fn bind_scanning_does_not_retry_unrelated_bind_errors() {
        for (windows, error) in [
            (false, std::io::Error::from_raw_os_error(10013)),
            (
                true,
                std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            ),
            (
                true,
                std::io::Error::from(std::io::ErrorKind::AddrNotAvailable),
            ),
        ] {
            let kind = error.kind();
            let mut error = Some(error);
            let mut attempts = 0;
            let result = bind_scanning_with("127.0.0.1", 13457, 100, windows, true, |_| {
                attempts += 1;
                std::future::ready(Err(error.take().unwrap()))
            })
            .await
            .unwrap_err();
            assert_eq!(attempts, 1);
            assert_eq!(
                result.downcast_ref::<std::io::Error>().unwrap().kind(),
                kind
            );
        }
    }

    #[tokio::test]
    async fn windows_default_webui_escapes_a_reserved_range_wider_than_the_scan() {
        for code in [10013, 10048] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let actual_port = listener.local_addr().unwrap().port();
            let mut available = Some(listener);
            let mut attempts = Vec::new();
            let (_, port) =
                bind_scanning_with("127.0.0.1", WEBUI_DEFAULT_PORT, 100, true, true, |addr| {
                    let (_, port) = addr.rsplit_once(':').unwrap();
                    let port = port.parse::<u16>().unwrap();
                    attempts.push(port);
                    std::future::ready(if port == 0 {
                        Ok(available.take().unwrap())
                    } else {
                        assert!((13225..=17320).contains(&port), "{addr}");
                        Err(std::io::Error::from_raw_os_error(code))
                    })
                })
                .await
                .unwrap();
            assert_eq!(port, actual_port);
            assert_eq!(attempts, (13457..=13556).chain([0]).collect::<Vec<_>>());
        }
    }

    #[tokio::test]
    async fn dynamic_fallback_requires_windows_and_preserves_the_bind_address() {
        for windows in [false, true] {
            let mut attempts = Vec::new();
            let error =
                bind_scanning_with("192.0.2.1", WEBUI_DEFAULT_PORT, 1, windows, true, |addr| {
                    attempts.push(addr);
                    std::future::ready(Err(std::io::Error::from(std::io::ErrorKind::AddrInUse)))
                })
                .await
                .unwrap_err();
            assert_eq!(attempts[0], "192.0.2.1:13457");
            assert!(format!("{error:#}").contains("no free port"));
            if windows {
                assert_eq!(&attempts[1..], ["192.0.2.1:0"]);
                assert!(format!("{error:#}").contains("failed to bind a system-assigned port"));
            } else {
                assert_eq!(attempts.len(), 1);
            }
        }
    }

    #[test]
    fn a_port_collision_suggests_both_webui_commands() {
        for code in [10013, 10048] {
            let error = anyhow::Error::from(std::io::Error::from_raw_os_error(code));
            let hint = bind_failure_hint(&error, true);
            assert!(hint.contains("reserved by Windows"));
            assert!(hint.contains("`/webui --port 20000`"));
            assert!(hint.contains("`atomcode webui --port 20000`"));
        }
        for kind in [
            std::io::ErrorKind::AddrNotAvailable,
            std::io::ErrorKind::PermissionDenied,
        ] {
            assert_eq!(
                bind_failure_hint(&std::io::Error::from(kind).into(), true),
                ""
            );
        }
    }

    #[tokio::test]
    async fn bind_scanning_skips_occupied_port() {
        // Hold a port, then scan starting at it → must skip to a higher free port.
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let busy = occupied.local_addr().unwrap().port();
        let (listener, port) = bind_scanning("127.0.0.1", busy, 50).await.unwrap();
        assert_ne!(port, busy);
        assert!(port > busy);
        drop(listener);
        drop(occupied);
    }

    #[test]
    fn cors_rejects_remote_and_opaque_origins() {
        assert!(!origin_is_allowed(
            "http://192.168.1.10:3000",
            Some("192.168.1.10:3000")
        ));
        assert!(!origin_is_allowed(
            "http://localhost.evil.example",
            Some("localhost.evil.example")
        ));
        assert!(!origin_is_allowed("null", Some("127.0.0.1:8787")));
        assert!(!origin_is_allowed(
            "file://local/index.html",
            Some("127.0.0.1:8787")
        ));
    }

    // ---- 蒲公英(Oray PGY)远程访问探测 ----

    /// 真实 macOS ifconfig 片段:物理 en0(BROADCAST)+ Tailscale utun6(100.x,
    /// POINTOPOINT)+ 蒲公英 utun7(172.16.x,POINTOPOINT)。仅蒲公英那个应入选。
    const IFCONFIG_SAMPLE: &str = "\
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 172.20.23.187 netmask 0xfffffc00 broadcast 172.20.23.255
utun6: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1280
\tinet 100.117.29.83 --> 100.117.29.83 netmask 0xffffffff
utun7: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1300
\tinet 172.16.2.14 --> 172.16.2.14 netmask 0xfffffc00
";

    #[test]
    fn pgy_candidates_picks_only_p2p_rfc1918() {
        // en0 排除(BROADCAST,非 POINTOPOINT);utun6 排除(100.64/10 CGNAT,
        // 非 RFC1918);仅 utun7 的蒲公英 IP 入选。
        assert_eq!(pgy_ipv4_candidates(IFCONFIG_SAMPLE), vec!["172.16.2.14"]);
    }

    #[test]
    fn pgy_candidates_excludes_rfc1918_on_non_p2p() {
        // 公司 LAN 走 172.16 但接口是 BROADCAST(非 POINTOPOINT)→ 不入选。
        let s = "en5: flags=8863<UP,BROADCAST,RUNNING,MULTICAST> mtu 1500\n\
                 \tinet 172.16.5.9 netmask 0xffff0000 broadcast 172.16.255.255\n";
        assert!(pgy_ipv4_candidates(s).is_empty());
    }

    #[test]
    fn pgy_candidates_is_segment_agnostic() {
        // 不依赖 172.16:10/8 与 192.168/16 的 POINTOPOINT 同样入选。
        let s = "utun9: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1300\n\
                 \tinet 10.8.0.3 --> 10.8.0.3 netmask 0xffffff00\n\
                 utun10: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1300\n\
                 \tinet 192.168.50.2 --> 192.168.50.2 netmask 0xffffff00\n";
        assert_eq!(pgy_ipv4_candidates(s), vec!["10.8.0.3", "192.168.50.2"]);
    }

    #[test]
    fn pgy_candidates_empty_when_none() {
        let s = "lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384\n\
                 \tinet 127.0.0.1 netmask 0xff000000\n";
        assert!(pgy_ipv4_candidates(s).is_empty());
    }

    #[test]
    fn pgy_pick_single_candidate() {
        assert_eq!(
            pgy_pick_ipv4(vec!["172.16.2.14".into()], None),
            Some("172.16.2.14".into())
        );
    }

    #[test]
    fn pgy_pick_zero_candidates_is_none() {
        assert_eq!(pgy_pick_ipv4(vec![], Some("172.16.2.14".into())), None);
    }

    #[test]
    fn pgy_pick_multi_disambiguates_via_log() {
        // 两个 POINTOPOINT VPN:日志自报 IP 命中其一 → 选中;否则 None。
        let cands = vec!["172.16.2.14".to_string(), "10.99.0.5".to_string()];
        assert_eq!(
            pgy_pick_ipv4(cands.clone(), Some("10.99.0.5".into())),
            Some("10.99.0.5".into())
        );
        assert_eq!(
            pgy_pick_ipv4(cands.clone(), Some("172.31.9.9".into())),
            None
        );
        assert_eq!(pgy_pick_ipv4(cands, None), None);
    }

    #[test]
    fn extract_ip_eq_parses_log_line() {
        assert_eq!(
            extract_ip_eq("2026-06-01 worker connected ip=172.16.2.14 gw=172.16.0.159"),
            Some("172.16.2.14".into())
        );
        assert_eq!(extract_ip_eq("no ip here"), None);
    }

    /// The whole CUE path, end to end: an IDE asks the daemon, the daemon asks
    /// the model, and the model's answer comes back as the text to insert.
    ///
    /// The provider is a mock SSE server, so this asserts the CHAIN — the
    /// route, the config boundary, the provider factory, the prompt, and the
    /// extraction — without a network or a credential.
    #[tokio::test(flavor = "current_thread")]
    async fn cue_completes_a_cursor_position_from_the_model() {
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let (url, request, task) = spawn_openai_sse("+counter").await;

        let mut config = Config::with_default_provider("p");
        config
            .providers
            .insert("p".into(), test_provider("test-model", url));
        config.cue.enabled = true;
        config
            .save(&Config::default_path())
            .expect("save cue test config");

        let state = chat_test_state(&home);
        let app = api_cue::routes().with_state(state);

        let body = serde_json::json!({
            "file_path": "src/main.ts",
            "language_id": "typescript",
            "prefix": "function main() {\n    let x = +",
            "suffix": ";\n}",
        });
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/cue/complete")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let payload: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        // The second plus is part of the insertion, even though the prefix
        // ends with the first one.
        assert_eq!(
            payload["completion"].as_str(),
            Some("+counter"),
            "the insertion must be preserved: {payload}"
        );
        assert_eq!(payload["model"].as_str(), Some("test-model"));

        let sent = tokio::time::timeout(std::time::Duration::from_secs(2), request)
            .await
            .expect("the provider must be called")
            .expect("provider request captured");
        assert!(
            sent.contains("let x = +"),
            "the request must carry the code before the cursor: {sent}"
        );
        assert!(
            sent.contains(";\\n}"),
            "the request must carry the code after the cursor: {sent}"
        );
        task.abort();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cue_disconnect_drops_the_upstream_request() {
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        use tokio::sync::Notify;

        struct NotifyOnDrop(Arc<Notify>);
        impl Drop for NotifyOnDrop {
            fn drop(&mut self) {
                self.0.notify_one();
            }
        }

        let home = ScopedChatHome::new();
        let started = Arc::new(Notify::new());
        let dropped = Arc::new(Notify::new());
        let upstream = Router::new().route(
            "/v1/chat/completions",
            post({
                let (started, dropped) = (started.clone(), dropped.clone());
                move |Json(_): Json<serde_json::Value>| {
                    let (started, dropped) = (started.clone(), dropped.clone());
                    async move {
                        let _on_drop = NotifyOnDrop(dropped);
                        started.notify_one();
                        std::future::pending::<StatusCode>().await
                    }
                }
            }),
        );
        let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            axum::serve(upstream_listener, upstream).await.unwrap();
        });

        let mut config = Config::with_default_provider("p");
        config.providers.insert(
            "p".into(),
            test_provider("test-model", format!("http://{upstream_addr}/v1")),
        );
        config.cue.enabled = true;
        config.cue.timeout_secs = 120;
        config.save(&Config::default_path()).unwrap();

        let app = api_cue::routes().with_state(chat_test_state(&home));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let body = r#"{"prefix":"const n = +"}"#;
        let request = format!(
            "POST /cue/complete HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len(),
        );
        client.write_all(request.as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), started.notified())
            .await
            .expect("daemon dispatched the provider request");
        drop(client);
        tokio::time::timeout(Duration::from_secs(3), dropped.notified())
            .await
            .expect("disconnect cancelled the provider request before the CUE deadline");

        task.abort();
        upstream_task.abort();
    }

    /// CUE is opt-in: a disabled configuration answers "no suggestion" rather
    /// than an error, and never calls the model.
    #[tokio::test(flavor = "current_thread")]
    async fn cue_says_nothing_when_it_is_disabled() {
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let mut config = Config::with_default_provider("p");
        config.cue.enabled = false;
        config
            .save(&Config::default_path())
            .expect("save cue test config");

        let state = chat_test_state(&home);
        let app = api_cue::routes().with_state(state);

        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/cue/complete")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::json!({"prefix": "let x = ", "suffix": ""}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let payload: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            payload["completion"].is_null(),
            "a disabled CUE offers nothing: {payload}"
        );
    }

    /// A request that carries more text than the daemon accepts is refused
    /// before it reaches the model — a whole repository must not be billed as
    /// one completion.
    #[tokio::test(flavor = "current_thread")]
    async fn cue_refuses_an_oversized_request() {
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let mut config = Config::with_default_provider("p");
        config.cue.enabled = true;
        config
            .save(&Config::default_path())
            .expect("save cue test config");

        let state = chat_test_state(&home);
        let app = api_cue::routes().with_state(state);

        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/cue/complete")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::json!({
                            "prefix": "a".repeat(100_000),
                            "suffix": "",
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    /// An answer the model reports as CUT OFF is a fragment, not a
    /// completion. Inserting half of it would put broken code in the user's
    /// file, so the daemon offers nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn cue_refuses_a_cut_off_answer() {
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let (url, _request, task) =
            spawn_openai_sse_with_finish("let x = println!();", Some("length")).await;

        let mut config = Config::with_default_provider("p");
        config
            .providers
            .insert("p".into(), test_provider("test-model", url));
        config.cue.enabled = true;
        config
            .save(&Config::default_path())
            .expect("save cue test config");

        let state = chat_test_state(&home);
        let app = api_cue::routes().with_state(state);

        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/cue/complete")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::json!({"prefix": "fn main() {", "suffix": "}"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let payload: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            payload["completion"].is_null(),
            "a cut-off answer must not be inserted: {payload}"
        );
        task.abort();
    }

    /// An answer longer than a completion is a model that lost the thread,
    /// not a completion. Truncating it would insert half a statement, so it
    /// is refused instead.
    #[tokio::test(flavor = "current_thread")]
    async fn cue_refuses_an_answer_longer_than_a_completion() {
        use tower::ServiceExt;

        let home = ScopedChatHome::new();
        let huge = "x".repeat(9 * 1024);
        let (url, _request, task) = spawn_openai_sse(&huge).await;

        let mut config = Config::with_default_provider("p");
        config
            .providers
            .insert("p".into(), test_provider("test-model", url));
        config.cue.enabled = true;
        config
            .save(&Config::default_path())
            .expect("save cue test config");

        let state = chat_test_state(&home);
        let app = api_cue::routes().with_state(state);

        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/cue/complete")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::json!({"prefix": "fn main() {", "suffix": "}"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let payload: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            payload["completion"].is_null(),
            "an over-long answer must not be inserted: {payload}"
        );
        task.abort();
    }
}

#[cfg(test)]
mod channel_mode_tests {
    use super::*;

    #[test]
    fn resolve_channel_header() {
        assert_eq!(resolve_client_mode("channel"), SessionMode::Channel);
        assert_eq!(resolve_client_mode("vscode"), SessionMode::Vscode);
        assert_eq!(resolve_client_mode("jetbrains"), SessionMode::Jetbrains);
        assert_eq!(resolve_client_mode("nope"), SessionMode::Ide);
    }

    #[test]
    fn known_clients_interactive_on_loopback_or_token() {
        assert!(client_interactive_permission(
            SessionMode::Ide,
            true,
            "0.0.0.0"
        ));
        assert!(client_interactive_permission(
            SessionMode::Channel,
            false,
            "127.0.0.1"
        ));
        assert!(client_interactive_permission(
            SessionMode::Vscode,
            false,
            "127.0.0.1"
        ));
        assert!(client_interactive_permission(
            SessionMode::Jetbrains,
            false,
            "localhost:17321"
        ));
        assert!(!client_interactive_permission(
            SessionMode::Channel,
            false,
            "0.0.0.0"
        ));
        assert!(!client_interactive_permission(
            SessionMode::Vscode,
            false,
            "0.0.0.0"
        ));
        assert!(!client_interactive_permission(
            SessionMode::Ide,
            false,
            "127.0.0.1"
        ));
    }

    #[test]
    fn user_input_is_limited_to_clients_that_answer_the_endpoint() {
        // Only WebUI and VS Code implement `/chat/user-input`, so other
        // client modes degrade to a Null answer even under the same trust
        // conditions as interactive permission.
        assert!(client_interactive_user_input(
            SessionMode::Webui,
            false,
            "127.0.0.1"
        ));
        assert!(client_interactive_user_input(
            SessionMode::Vscode,
            false,
            "127.0.0.1"
        ));
        // Token-protected webui is interactive regardless of bind host.
        assert!(client_interactive_user_input(
            SessionMode::Webui,
            true,
            "0.0.0.0"
        ));
        // Interactive-permission clients without the typed answer endpoint.
        assert!(!client_interactive_user_input(
            SessionMode::Channel,
            false,
            "127.0.0.1"
        ));
        assert!(!client_interactive_user_input(
            SessionMode::Jetbrains,
            false,
            "localhost:17321"
        ));
        // VS Code but untrusted: non-loopback and no token.
        assert!(!client_interactive_user_input(
            SessionMode::Vscode,
            false,
            "0.0.0.0"
        ));
    }

    #[test]
    fn vscode_needs_the_request_level_capability_declaration() {
        // The WebUI always implements the answer endpoint; a VS Code client
        // must declare it on the request. An older extension that omits the
        // declaration degrades immediately instead of idling out the fallback
        // timeout on every question.
        assert!(chat_user_input_interactive(
            SessionMode::Webui,
            false,
            "127.0.0.1",
            None
        ));
        assert!(chat_user_input_interactive(
            SessionMode::Vscode,
            false,
            "127.0.0.1",
            Some(true)
        ));
        assert!(!chat_user_input_interactive(
            SessionMode::Vscode,
            false,
            "127.0.0.1",
            None
        ));
        assert!(!chat_user_input_interactive(
            SessionMode::Vscode,
            false,
            "127.0.0.1",
            Some(false)
        ));
        // Token-protected vscode still needs the declaration: trust does not
        // imply the client speaks the answer endpoint.
        assert!(!chat_user_input_interactive(
            SessionMode::Vscode,
            true,
            "0.0.0.0",
            None
        ));
    }

    #[test]
    fn remote_no_auth_guard_only_gates_unauth_plus_remote_bind() {
        use RemoteNoAuthGuard::*;
        // Token-enforcing daemon is always safe, even bound to 0.0.0.0.
        assert_eq!(evaluate_remote_no_auth_guard(true, "0.0.0.0", None), Safe);
        // Unauthenticated but loopback-only is safe (VSCode / standalone local),
        // including bare + bracketed IPv6 loopback.
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "127.0.0.1", None),
            Safe
        );
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "localhost:17321", None),
            Safe
        );
        assert_eq!(evaluate_remote_no_auth_guard(false, "::1", None), Safe);
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "[::1]:13456", None),
            Safe
        );
        // `::` (all IPv6 interfaces) is NOT loopback → still gated.
        assert_eq!(evaluate_remote_no_auth_guard(false, "::", None), Refuse);
        // The dangerous combo — unauthenticated + remotely reachable — refuses…
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "0.0.0.0", None),
            Refuse
        );
        // …including a bind to a specific routable IP (peers can still reach it).
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "10.247.58.157", None),
            Refuse
        );
    }

    #[test]
    fn remote_no_auth_guard_env_opt_in_downgrades_to_warning() {
        use RemoteNoAuthGuard::*;
        // Explicit opt-in (for operators with real network isolation) → warn, not refuse.
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "0.0.0.0", Some("1")),
            AllowedWithWarning
        );
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "0.0.0.0", Some("true")),
            AllowedWithWarning
        );
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "0.0.0.0", Some("TRUE")),
            AllowedWithWarning
        );
        // A non-affirmative value is NOT an opt-in — still refuse.
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "0.0.0.0", Some("0")),
            Refuse
        );
        assert_eq!(
            evaluate_remote_no_auth_guard(false, "0.0.0.0", Some("")),
            Refuse
        );
        // The override never loosens a safe combo (stays Safe, no spurious warning).
        assert_eq!(
            evaluate_remote_no_auth_guard(true, "0.0.0.0", Some("1")),
            Safe
        );
    }

    #[test]
    fn remote_no_auth_messages_interpolate_bound_addr_and_env_name() {
        // Guards against a `bail!`/`format!` capture regression: the real address
        // and env-var name must appear, never the literal `{bound}` placeholder.
        let refuse = remote_no_auth_refuse_message("10.247.58.157");
        assert!(refuse.contains("10.247.58.157"), "{refuse}");
        assert!(refuse.contains(ALLOW_REMOTE_NO_AUTH_ENV), "{refuse}");
        assert!(!refuse.contains("{bound}"), "{refuse}");

        let warn = remote_no_auth_warn_message("0.0.0.0");
        assert!(warn.contains("0.0.0.0"), "{warn}");
        assert!(warn.contains(ALLOW_REMOTE_NO_AUTH_ENV), "{warn}");
    }

    #[tokio::test]
    async fn effective_bind_host_prefers_the_prebound_listeners_real_addr() {
        // No prebound listener → the `host` string is used verbatim.
        assert_eq!(effective_bind_host("127.0.0.1", None), "127.0.0.1");
        // A listener bound to 0.0.0.0 is authoritative even if `host` LIES
        // "127.0.0.1" — this is what closes the guard-bypass gap.
        let public = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
        assert_eq!(effective_bind_host("127.0.0.1", Some(&public)), "0.0.0.0");
        // A loopback listener reports loopback regardless of the host string.
        let loopback = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        assert_eq!(effective_bind_host("0.0.0.0", Some(&loopback)), "127.0.0.1");
    }

    #[test]
    fn request_approval_mode_overrides_global_mode() {
        let _mode_guard = live_api::ScopedApprovalModeForTest::new();
        live_api::live_set_mode(crate::approval_mode::ApprovalMode::Build);
        assert_eq!(
            effective_chat_approval_mode(Some(crate::approval_mode::ApprovalMode::Plan)),
            crate::approval_mode::ApprovalMode::Plan
        );

        live_api::live_set_mode(crate::approval_mode::ApprovalMode::Auto);
        assert_eq!(
            effective_chat_approval_mode(None),
            crate::approval_mode::ApprovalMode::Auto
        );
    }

    #[test]
    fn interactive_responder_is_required_for_prompt_required_modes() {
        use crate::approval_mode::ApprovalMode;

        assert!(approval_mode_requires_responder(ApprovalMode::Build));
        assert!(approval_mode_requires_responder(ApprovalMode::AcceptEdits));
        assert!(!approval_mode_requires_responder(ApprovalMode::Auto));
        assert!(!approval_mode_requires_responder(ApprovalMode::Plan));
    }
}

#[cfg(test)]
mod resolve_daemon_token_tests {
    use super::*;

    #[test]
    fn env_token_takes_priority_and_registers() {
        let store = auth_token::WebuiTokenStore::new();
        let t = resolve_daemon_token(Some("env-tok".to_string()), &store);
        assert_eq!(t, "env-tok");
        assert!(store.is_valid("env-tok"));
    }

    #[test]
    fn empty_env_falls_back_to_random_mint() {
        let store = auth_token::WebuiTokenStore::new();
        let t = resolve_daemon_token(None, &store);
        assert!(!t.is_empty());
        assert!(store.is_valid(&t));
    }
}

#[cfg(test)]
mod task_spec_source_tests {
    use super::*;
    use atomcode_kernel::session::{retention, InjectionOrigin, LoggedEvent, SessionEvent};
    #[test]
    fn restored_user_turn_takes_precedence_over_shifted_runtime_positions() {
        use atomcode_capabilities::session::{SessionMeta, TurnStat};
        use atomcode_kernel::message::SessionSnapshot;
        let events = [8, 9].map(|turn| LoggedEvent {
            seq: turn * 10,
            at: turn * 1000,
            event: SessionEvent::UserMessage {
                turn,
                text: "continue".into(),
                images: vec![],
            },
        });
        let snapshot =
            SessionSnapshot::new(atomcode_kernel::session::derive_messages_with_meta(&events));
        let mut meta = SessionMeta::new("shifted", "/project", 1);
        // The runtime had an extra system message, so offset 1 looks like turn 8.
        meta.turn_stats.push(TurnStat {
            turn_id: 8,
            after_message: 2,
            position_valid: true,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 1,
            total_tokens: 1,
            errored: false,
            used_tokens: 1,
            ctx_window: 1000,
            model_usage: Vec::new(),
        });
        let times = TurnTimestamps::from([8, 9].map(|turn| {
            (
                turn,
                TurnTimestamp {
                    started_at: Some(turn * 1000),
                    completed_at: Some(turn * 1000 + 500),
                },
            )
        }));
        let mut messages: Vec<_> = snapshot
            .messages
            .iter()
            .map(MessageInfo::from_kernel)
            .collect();
        for (message, source) in messages
            .iter_mut()
            .zip(spec_sources_from_events(&snapshot, &events).users)
        {
            message.attach_user_source(source);
        }
        attach_snapshot_message_timestamps(&mut messages, &snapshot, &meta, &times);
        let wire = serde_json::to_value(&messages).unwrap();
        assert_eq!(wire[0]["turn_id"], 8);
        assert_eq!(wire[1]["turn_id"], 9);
        assert_eq!(wire[1]["created_at"], 9000);
    }

    /// Every part of a turn that was spoken into had the time of the whole turn.
    #[test]
    fn a_message_sent_into_a_running_turn_has_its_own_time() {
        use atomcode_capabilities::session::{PresentationFile, SessionMeta};
        use atomcode_kernel::{event::StopReason, message::SessionSnapshot};
        let said = |turn| SessionEvent::UserMessage {
            turn,
            text: "do it".into(),
            images: vec![],
        };
        let reply = |turn| SessionEvent::AssistantMessage {
            turn,
            round: 1,
            text: "done".into(),
            tool_calls: vec![],
            reasoning: String::new(),
            reasoning_blocks: vec![],
            meta: Some(atomcode_kernel::message::MessageMeta {
                turn_id: turn,
                ..Default::default()
            }),
        };
        let end = |turn| SessionEvent::TurnEnd {
            turn,
            stop: StopReason::Stopped,
            error: None,
        };
        let log = |facts: Vec<(u64, SessionEvent)>| -> Vec<LoggedEvent> {
            (1..)
                .zip(facts)
                .map(|(seq, (at, event))| LoggedEvent { seq, at, event })
                .collect()
        };
        let times = |events: &[LoggedEvent]| -> Vec<Option<u64>> {
            let session = crate::legacy_convert::CatalogSessionView {
                snapshot: SessionSnapshot::new(
                    atomcode_kernel::session::derive_messages_with_meta(events),
                ),
                meta: SessionMeta::new("spoken-into", "/project", 1),
                presentation: PresentationFile::default(),
            };
            let turns = session_turn_timestamps("", "spoken-into", Some(events));
            let storage = NativeSessionManager::with_root(std::env::temp_dir());
            let shown =
                merge_session_messages_for_display(&session, &turns, &storage, Some(events), false)
                    .unwrap();
            // A page that joins a running session is told the same times.
            let mut live: Vec<_> = session
                .snapshot
                .messages
                .iter()
                .map(MessageInfo::from_kernel)
                .collect();
            let sources = spec_sources_from_events(&session.snapshot, events);
            for (info, source) in live.iter_mut().zip(&sources.users) {
                info.attach_user_source(*source);
            }
            attach_snapshot_message_timestamps(&mut live, &session.snapshot, &session.meta, &turns);
            sources.attach_times(&mut live);
            let of = |messages: &[MessageInfo]| -> Vec<_> {
                messages.iter().map(|message| message.created_at).collect()
            };
            assert_eq!(of(&shown), of(&live));
            of(&shown)
        };
        let started = |turn| SessionEvent::TurnStart { turn };
        let mut facts = vec![
            (1_000, started(1)),
            (1_001, said(1)),
            (5_000, reply(1)),
            (6_000, said(1)),
            (7_000, reply(1)),
            (8_000, said(1)),
            (8_500, reply(1)),
            (9_000, end(1)),
            // Started by the agent itself: the first message in it joined it too.
            (10_000, started(2)),
            (11_000, reply(2)),
            (12_000, said(2)),
            (13_000, reply(2)),
            (14_000, end(2)),
        ];
        let first = [1_000, 6_000, 6_000, 8_000, 8_000, 9_000].map(Some);
        assert_eq!(times(&log(facts.clone()))[..6], first);
        assert_eq!(
            times(&log(facts.clone()))[6..],
            [12_000, 12_000, 14_000].map(Some)
        );
        // A page opened while the next turn runs holds what came before it.
        let mut running = facts.clone();
        running.extend([(20_000, started(3)), (20_001, said(3)), (21_000, reply(3))]);
        let events = log(running);
        let mut before =
            SessionSnapshot::new(atomcode_kernel::session::derive_messages_with_meta(&events));
        before.messages.truncate(9);
        let sources = spec_sources_from_events(&before, &events);
        let turns: Vec<_> = sources.users.iter().flatten().map(|s| s.turn).collect();
        assert_eq!(turns, [1, 1, 1, 2]);
        assert_eq!(sources.times[2], Some(6_000));
        // Nothing of a turn that still runs is over yet.
        facts.pop();
        assert_eq!(times(&log(facts))[6..], [None, Some(12_000), None]);
        // A session kept by an older version has one time for all of a turn.
        let converted = vec![
            (1_000, started(1)),
            (1_000, said(1)),
            (1_000, reply(1)),
            (1_000, said(1)),
            (1_000, reply(1)),
            (9_000, end(1)),
        ];
        assert_eq!(
            times(&log(converted)),
            [1_000, 9_000, 1_000, 9_000].map(Some)
        );
    }

    /// The page puts what was said into a running turn with that turn by its
    /// number. A session kept by an older version gave it one of its own, and
    /// every message after it the time of the turn before.
    #[test]
    fn a_converted_session_shows_a_message_sent_into_a_turn_with_that_turn() {
        use atomcode_capabilities::session::{PresentationFile, SessionMeta, StorageOwner};
        use atomcode_kernel::message::{Message, MessageMeta, SessionSnapshot};
        let reply = |turn_id, round| {
            let mut reply = Message::assistant("done", vec![]);
            reply.meta = Some(MessageMeta {
                turn_id,
                round,
                ..Default::default()
            });
            reply
        };
        let snapshot = SessionSnapshot::new(vec![
            Message::user("one"),
            reply(1, 1),
            Message::user("into one"),
            reply(1, 2),
            Message::user("two"),
            reply(2, 1),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let storage = NativeSessionManager::with_root(dir.path());
        let lease = storage.acquire_lease("older").unwrap();
        let mut meta = SessionMeta::new("older", "/project", 1);
        meta.owner = StorageOwner::Native;
        storage
            .commit_native_import(
                &lease,
                Some(&snapshot),
                Some(&PresentationFile::default()),
                &meta,
            )
            .unwrap();
        std::fs::write(
            dir.path().join("older.jsonl"),
            concat!(
                r#"{"v":1,"ts":1900,"started_at":1000,"session_id":"older","turn_id":1}"#,
                "\n",
                r#"{"v":1,"ts":2900,"started_at":2000,"session_id":"older","turn_id":2}"#,
                "\n",
            ),
        )
        .unwrap();
        assert!(storage.open_as_events(&lease).unwrap());

        let events = storage.load_events("older").unwrap();
        let session = crate::legacy_convert::CatalogSessionView {
            snapshot: storage.load_snapshot("older").unwrap(),
            meta: storage.read_meta("older").unwrap(),
            presentation: PresentationFile::default(),
        };
        let turns = session_turn_timestamps("", "older", Some(&events));
        let shown =
            merge_session_messages_for_display(&session, &turns, &storage, Some(&events), false)
                .unwrap();
        let said: Vec<_> = shown
            .iter()
            .filter(|message| message.role == "user")
            .map(|message| {
                (
                    message.content.as_str(),
                    message.turn_id,
                    message.created_at,
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                ("one", Some(1), Some(1000)),
                ("into one", Some(1), Some(1000)),
                ("two", Some(2), Some(2000)),
            ]
        );
        // How long a turn took is read off when its replies were done.
        let done: Vec<_> = shown
            .iter()
            .filter(|message| message.role == "assistant")
            .map(|message| message.created_at)
            .collect();
        assert_eq!(done, [Some(1900), Some(1900), Some(2900)]);
    }

    #[test]
    fn source_buttons_use_native_event_ids_even_when_user_text_is_identical() {
        let text = "identical original text";
        let event = |seq, event| LoggedEvent { seq, at: 0, event };
        let events = vec![
            event(
                1,
                SessionEvent::UserMessage {
                    turn: 1,
                    text: text.into(),
                    images: vec![],
                },
            ),
            event(
                2,
                SessionEvent::Injected {
                    turn: 1,
                    text: text.into(),
                    origin: InjectionOrigin::Reminder,
                },
            ),
            event(
                3,
                SessionEvent::UserMessage {
                    turn: 2,
                    text: text.into(),
                    images: vec![],
                },
            ),
            event(
                4,
                SessionEvent::ContextRetention {
                    turn: 2,
                    source: 3,
                    active: true,
                    bytes: text.len(),
                    sha256: retention::digest(text),
                },
            ),
        ];
        let mut snapshot = atomcode_kernel::message::SessionSnapshot::new(
            atomcode_kernel::session::derive_messages_with_meta(&events),
        );
        snapshot
            .messages
            .insert(0, atomcode_kernel::message::Message::system("root prompt"));
        assert_eq!(
            spec_sources_from_events(&snapshot, &events).users,
            vec![
                None,
                Some(UserSource {
                    seq: 1,
                    turn: 1,
                    pinned: false
                }),
                None,
                Some(UserSource {
                    seq: 3,
                    turn: 2,
                    pinned: true
                })
            ]
        );
        // Left for the agent since: the snapshot does not hold it yet.
        let mut events = events;
        events.push(event(
            5,
            SessionEvent::Injected {
                turn: 2,
                text: "switched modes".into(),
                origin: InjectionOrigin::Reminder,
            },
        ));
        assert_eq!(
            spec_sources_from_events(&snapshot, &events)
                .users
                .iter()
                .map(|source| source.map(|source| source.seq))
                .collect::<Vec<_>>(),
            [None, Some(1), None, Some(3)]
        );
        snapshot
            .messages
            .push(atomcode_kernel::message::Message::user(
                "stale extra message",
            ));
        assert!(
            spec_sources_from_events(&snapshot, &events)
                .users
                .iter()
                .all(Option::is_none),
            "a stale projection must not guess identities from individual matching texts"
        );
    }
}
