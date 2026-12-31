//! Live ACP session table, session teardown handlers, and wire-id helpers.
//!
//! Owns the shared [`Sessions`] map (live sessions keyed by their ACP wire id)
//! together with the handlers that mutate it (`session/cancel`, `session/close`,
//! `session/delete`), the wire-id ↔ native-id round-trip helpers, and the
//! message-id/title/additional-directories helpers the turn loop and session
//! lifecycle share. Persistence ownership stays with the native
//! [`SessionManager`]: ACP wire ids are `acp-<native id>` so every wire id
//! round-trips to the single native session catalog shared with the CLI/TUI —
//! no second persistence model.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use agent_client_protocol::schema::v1::{
    CloseSessionResponse, DeleteSessionResponse, SessionConfigOption, SessionId,
};
use agent_client_protocol::Error as AcpError;
use atomcode_capabilities::session::{CatalogScan, SessionManager, SessionMeta, SessionStoreError};
use atomcode_capabilities::tools::todo::{TodoItem, TodoStatus};
use atomcode_coding::front_end::FrontEnd;
use atomcode_coding::{CodingAgentConfig, CodingRuntime, RuntimeMode};
use atomcode_host_api::HostControl;
#[cfg(test)]
use atomcode_host_api::HostEvent;
use atomcode_kernel::event::{AgentCommand, AgentEvent};
use tokio::sync::mpsc;
use tokio::sync::Mutex;

// ── Session table ─────────────────────────────────────────────────────────────

/// Per-session state held in the shared table.
pub struct SessionState {
    /// What this session is driven with: the handle protocol
    /// (`docs/adr/0021` §1), the same one the full-screen UI uses.
    pub commands: mpsc::UnboundedSender<AgentCommand>,
    /// And what is asked of the host above it (§2).
    pub control: Arc<dyn HostControl>,
    /// The turn's facts, as the contract says them.
    pub events: Arc<Mutex<mpsc::UnboundedReceiver<AgentEvent>>>,
    /// Holds the session log the host checks "is what you saw still current"
    /// against, which is also where `/undo` reads how far it has seen.
    pub front_end: Arc<FrontEnd>,
    pub(crate) turns: Option<Arc<super::turn::SessionTurns>>,
    /// Native session id (the single persistence owner's key). The ACP wire id
    /// is `acp-<native_id>`; resume/delete/list all round-trip through it.
    pub native_id: String,
    /// Working directory the session was created in (from `session/new` cwd).
    pub cwd: std::path::PathBuf,
    /// Kernel operating mode (mapped to the ACP `SessionModeId` wire name).
    pub current_mode: RuntimeMode,
    /// The session config option catalog with per-session current values.
    pub config_options: Vec<SessionConfigOption>,
    /// (prompt, completion) tokens accumulated from `AgentEvent::Usage` events
    /// across the session's turns, for `/usage` and `/cost`.
    pub usage: (u64, u64),
    /// Current native plan projection with successful live todo updates applied.
    pub todos: Vec<TodoItem>,
    /// Auto-derived display title (from the first real user prompt),
    /// broadcast once via the stable v1 `session_info_update` notification.
    /// `None` until the first content-bearing turn completes.
    pub title: Option<String>,
    /// Additional workspace roots beyond `cwd`, from the session lifecycle
    /// request's `additionalDirectories` (protocol capability
    /// `sessionCapabilities.additionalDirectories`). Kept for `session/list`
    /// reporting; the session's effective filesystem semantics remain the
    /// kernel's single pinned `working_dir` (see the module docs).
    pub additional_directories: Vec<std::path::PathBuf>,
    /// What the agent in this session says it offers, as it last said it.
    ///
    /// Not this file's to know: rows register commands into the catalog that
    /// travels with `AgentDescription`, and every front end reads it rather
    /// than keeping a list (`docs/adr/0019`, `docs/adr/0021` §10).
    pub catalog: Arc<Mutex<Vec<atomcode_kernel::agent::CommandDescription>>>,
}

/// Live ACP sessions, keyed by session id.
///
/// Sessions are removed and torn down by the explicit `session/close` and
/// `session/delete` handlers (see [`handle_close_session`] /
/// [`handle_delete_session`]). The remaining gap: a session whose kernel agent
/// finishes on its own (e.g. an internal stop) is not auto-pruned — it stays in
/// the table until the client closes/deletes it or the whole connection ends
/// (connection teardown drains and awaits all remaining sessions).
pub type Sessions = Arc<Mutex<HashMap<String, SessionState>>>;

/// A host that says yes and remembers what it was asked.
///
/// For criteria about *what the screen asks of a host* — which is what the
/// option handlers do now that resolving a model is the host's job.
/// The sentence a goal's end is said in on this channel — the screen's own
/// words, `✓`/`⚠` included, so an ACP client reads what the terminal shows.
pub(crate) fn goal_ended_words(condition: &str, met: bool) -> String {
    use atomcode_i18n::screen::{t, Msg};
    if met {
        format!("✓ {}", t(Msg::GoalMet { condition }))
    } else {
        format!("⚠ {}", t(Msg::GoalGaveUp { condition }))
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct RecordingHost {
    pub asked: std::sync::Mutex<Vec<atomcode_host_api::HostCommand>>,
    /// Answers, in order. Empty (or exhausted) answers `Done`.
    pub replies: std::sync::Mutex<std::collections::VecDeque<atomcode_host_api::HostReply>>,
}

#[cfg(test)]
#[async_trait::async_trait]
impl HostControl for RecordingHost {
    async fn call(
        &self,
        command: atomcode_host_api::HostCommand,
    ) -> Result<atomcode_host_api::HostReply, atomcode_host_api::HostError> {
        self.asked.lock().expect("poisoned").push(command);
        Ok(self
            .replies
            .lock()
            .expect("poisoned")
            .pop_front()
            .unwrap_or(atomcode_host_api::HostReply::Done))
    }
    fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
        mpsc::unbounded_channel().1
    }
}

/// A host that answers nothing, for criteria whose sessions are never asked.
///
/// Test-only: a session built by hand has no runtime behind it, and a criterion
/// that needed one would be testing the runtime instead of the thing it names.
#[cfg(test)]
pub(crate) struct SilentHost;

#[cfg(test)]
#[async_trait::async_trait]
impl HostControl for SilentHost {
    async fn call(
        &self,
        _command: atomcode_host_api::HostCommand,
    ) -> Result<atomcode_host_api::HostReply, atomcode_host_api::HostError> {
        Err(atomcode_host_api::HostError::Unavailable)
    }
    fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
        mpsc::unbounded_channel().1
    }
}

/// The host ACP presents to the contract.
///
/// The model-resolving closure was already here — it is what `session/new` was
/// given so `/model` could re-resolve a session's configuration. It used to be
/// called from the option handler, which then handed a finished
/// `CodingAgentConfig` to the runtime. That is the host's job, and
/// `HostCommand::SwitchModel` asks for it by name: the closure did not go away,
/// it moved behind the contract where every front end reaches it the same way.
///
/// The rest is deliberately empty. ACP has no settings file of its own, no
/// provider table to list and nobody signed in — `HostConfig`'s defaults say
/// exactly that, and saying it by default is better than inventing answers.
pub(crate) struct AcpHost {
    resolve_model: Option<std::sync::Arc<crate::acp::SessionModelResolver>>,
    /// What this session runs on now, so `current()` and the working directory
    /// survive a model switch.
    current: CodingAgentConfig,
}

impl crate::host::HostConfig for AcpHost {
    fn for_model(&self, model: &str) -> Result<CodingAgentConfig, String> {
        let resolve = self
            .resolve_model
            .as_ref()
            .ok_or("this host does not resolve models")?;
        let mut next = resolve(model).ok_or_else(|| {
            atomcode_config::i18n::t(atomcode_config::i18n::Msg::AcpModelMissing { model })
                .into_owned()
        })?;
        // The session's working directory stays authoritative across a switch —
        // the same rule the option handler kept when it resolved configs itself.
        next.working_dir = self.current.working_dir.clone();
        Ok(next)
    }

    fn current(&self) -> Result<CodingAgentConfig, String> {
        Ok(self.current.clone())
    }
}

// ── ID helpers ────────────────────────────────────────────────────────────────

/// ACP wire prefix: every wire [`SessionId`] is `acp-<native session id>` so it
/// round-trips to the native [`SessionManager`] catalog (the single persistence
/// owner) without a side table.
const SESSION_ID_PREFIX: &str = "acp-";

/// The ACP wire id for a native session id.
pub fn wire_session_id(native_id: &str) -> SessionId {
    SessionId::new(format!("{SESSION_ID_PREFIX}{native_id}"))
}

/// Recover the native session id from an ACP wire id. `None` for ids that were
/// not minted by this agent (never a valid resume/delete target).
pub fn native_id_from_wire(session_id: &SessionId) -> Option<&str> {
    session_id.0.strip_prefix(SESSION_ID_PREFIX)
}

/// Allocate the next `messageId` from the shared per-connection counter.
///
/// One id is consumed per LLM output round (see `run_prompt_turn`) and per
/// replayed message (`replay_entries_to_v1_updates`); the counter is shared by
/// the v1 and v2 chains (see `serve_over`) so ids never collide across
/// protocol generations.
pub fn next_message_id(msg_ids: &AtomicU64) -> String {
    format!("m{}", msg_ids.fetch_add(1, Ordering::Relaxed) + 1)
}

/// Derive a display title from the first real user prompt, mirroring the
/// native `SessionMeta::auto_name_from_messages` fallback (first line,
/// control chars → space, ≤40 chars). Returns `None` for empty/whitespace-only
/// prompts, so attachment-only turns never title the session.
///
/// Also returns `None` when the first line is a slash-command invocation
/// (`/word …`): known commands are handled before the turn reaches here, so a
/// slash-shaped prompt arriving is an UNKNOWN command that fell through to the
/// kernel — titling the session with the literal `/nope …` string would be
/// wrong. A leading path (`/usr/bin/x …`) is NOT command-shaped (its first
/// token contains a `/`) and still titles normally.
pub fn derive_title(text: &str) -> Option<String> {
    // Title from what the person typed, not from a file they attached.
    let typed = without_embedded_context(text);
    let first_line = typed
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    if looks_like_slash_command(first_line) {
        return None;
    }
    let name: String = first_line
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(40)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// `text` without the blocks [`crate::acp::dispatch::embedded_text`] inlined.
fn without_embedded_context(text: &str) -> String {
    const OPEN: &str = "<context ref=\"";
    const CLOSE: &str = "\n</context>";
    let mut typed = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        typed.push_str(&rest[..start]);
        rest = match rest[start..].find(CLOSE) {
            Some(end) => &rest[start + end + CLOSE.len()..],
            None => "",
        };
    }
    typed.push_str(rest);
    typed
}

/// Whether `first_line` is a slash-command invocation (`/word` or `/word args`)
/// rather than a real prompt or a leading filesystem path. Command-shaped means:
/// starts with `/`, and its first whitespace-delimited token is `/` + an
/// identifier (`[A-Za-z][A-Za-z0-9_-]*`) with no further `/` — so `/nope` and
/// `/foo bar` match, but `/usr/bin/x` (a path) does not.
fn looks_like_slash_command(first_line: &str) -> bool {
    let Some(rest) = first_line.trim_start().strip_prefix('/') else {
        return false;
    };
    let mut chars = rest.chars();
    // The char immediately after `/` must start an identifier — a leading space
    // (`/ and then`) or digit (`/123`) is not a command shape.
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    // The rest of the first token must be identifier chars; whitespace ends the
    // token (`/foo bar` → command), any other char (e.g. `/` in `/usr/bin/x`)
    // means it is a path/expression, not a command.
    for c in chars {
        if c.is_whitespace() {
            break;
        }
        if !(c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return false;
        }
    }
    true
}

/// Validate `additionalDirectories` from a session lifecycle request.
///
/// Protocol MUST: every entry is an absolute path (a relative entry would
/// silently resolve against the agent's own cwd and break the session's
/// filesystem-root contract). Returns the validated list or an invalid-params
/// error.
pub fn validate_additional_directories(additional: &[std::path::PathBuf]) -> Result<(), AcpError> {
    for dir in additional {
        if !dir.is_absolute() {
            return Err(AcpError::invalid_params().data(format!(
                "additionalDirectories entries must be absolute paths (got `{}`)",
                dir.display()
            )));
        }
    }
    Ok(())
}

// ── session table registration ────────────────────────────────────────────────

/// Register an already-spawned [`CodingRuntime`] in the live table under its
/// wire id. Shared by the new and resume paths.
pub async fn register_session(
    sessions: &Sessions,
    runtime: CodingRuntime,
    // The one the runtime was **built with** — see `engine::spawn_session` for
    // why it cannot be made here.
    front_end: Arc<FrontEnd>,
    config: CodingAgentConfig,
    resolve_model: Option<std::sync::Arc<crate::acp::SessionModelResolver>>,
    cwd: std::path::PathBuf,
    config_options: &[SessionConfigOption],
    additional_directories: Vec<std::path::PathBuf>,
) -> Result<SessionId, agent_client_protocol::Error> {
    // The runtime owns session identity: a session-bearing prepare always
    // reports its native id. Missing it means the prepare ran session-less,
    // which cannot round-trip through the ACP lifecycle — fail closed.
    let initialized = async {
        let session = runtime.session.as_ref().ok_or_else(|| {
            agent_client_protocol::util::internal_error("acp: runtime reported no session id")
        })?;
        let current_mode = runtime.handle.mode().await.map_err(|error| {
            agent_client_protocol::util::internal_error(format!(
                "cannot read runtime mode: {error}"
            ))
        })?;
        let selection = runtime.handle.model_selection().await.map_err(|error| {
            agent_client_protocol::util::internal_error(format!(
                "cannot read model selection: {error}"
            ))
        })?;
        let mut catalog = config_options.to_vec();
        super::options::set_config_selection(
            &mut catalog,
            super::options::MODE_CONFIG_ID,
            current_mode.wire(),
        );
        if !selection.model.is_empty() {
            super::options::set_config_selection(
                &mut catalog,
                super::options::MODEL_CONFIG_ID,
                &selection.model,
            );
        }
        super::options::set_config_selection(
            &mut catalog,
            super::options::REASONING_EFFORT_CONFIG_ID,
            selection.reasoning_effort.as_deref().unwrap_or("off"),
        );
        let restored = session
            .resumed
            .then(|| load_restored_view(&config, &session.id))
            .transpose()?;
        Ok::<_, AcpError>((session.id.clone(), current_mode, catalog, restored))
    }
    .await;
    let (native_id, current_mode, catalog_options, restored) = match initialized {
        Ok(initialized) => initialized,
        Err(error) => {
            let _ = runtime.handle.shutdown().await;
            return Err(error);
        }
    };
    let resumed = restored.is_some();
    let RestoredView {
        title,
        todos,
        usage,
    } = restored.unwrap_or_default();
    let host: Arc<dyn crate::host::HostConfig> = Arc::new(AcpHost {
        resolve_model,
        current: config.clone(),
    });
    let handle = runtime.handle.clone();
    let connection = crate::host::connect(runtime, front_end.clone(), config, Some(host))
        .map_err(agent_client_protocol::util::internal_error)?;
    let atomcode_host_api::HostConnection {
        commands,
        events,
        control,
        ..
    } = connection;
    let host_events = control.subscribe();

    // Ask to be told what this agent offers, and wait briefly for the answer.
    // The description is pushed to whoever subscribes (`harness/src/feed.rs`),
    // and this channel never did.
    let events = Arc::new(Mutex::new(events));
    let catalog = Arc::new(Mutex::new(Vec::new()));
    let initial = take_first_description(&commands, &native_id, &events, &catalog).await;
    let turns = super::turn::SessionTurns::new(handle, host_events, initial, resumed);

    let id = wire_session_id(&native_id);
    sessions.lock().await.insert(
        id.0.to_string(),
        SessionState {
            commands,
            control,
            events,
            front_end,
            turns: Some(Arc::new(turns)),
            native_id,
            cwd,
            current_mode,
            config_options: catalog_options,
            usage,
            todos,
            title,
            additional_directories,
            catalog,
        },
    );
    Ok(id)
}

#[derive(Default)]
struct RestoredView {
    title: Option<String>,
    todos: Vec<TodoItem>,
    usage: (u64, u64),
}

/// The session's own task list, as this channel keeps it.
fn native_todos(
    snapshot: &atomcode_kernel::message::SessionSnapshot,
    manager: &SessionManager,
    id: &str,
) -> Vec<TodoItem> {
    atomcode_coding::session_todo_state(snapshot, manager, id)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| {
            let status = match item.status.as_str() {
                "pending" => TodoStatus::Pending,
                "in_progress" => TodoStatus::InProgress,
                "completed" => TodoStatus::Completed,
                _ => return None,
            };
            Some(TodoItem {
                content: item.content,
                status,
            })
        })
        .collect()
}

/// Read the plan again after the conversation was taken back: the calls this
/// channel followed to build its copy may be among what was undone. Answers the
/// list when it is not the one held before.
pub(crate) async fn refresh_todos(sessions: &Sessions, sid: &SessionId) -> Option<Vec<TodoItem>> {
    let (turns, cwd, id) = {
        let map = sessions.lock().await;
        let state = map.get(sid.0.as_ref())?;
        (
            state.turns.clone()?,
            state.cwd.clone(),
            state.native_id.clone(),
        )
    };
    let snapshot = match turns.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::warn!(%error, session = id, "acp: the plan could not follow an undo");
            return None;
        }
    };
    let manager =
        SessionManager::for_project(&cwd, &atomcode_coding::config::product_dirs_from_env());
    let todos = native_todos(&snapshot, &manager, &id);
    let mut map = sessions.lock().await;
    let state = map.get_mut(sid.0.as_ref())?;
    let same = state.todos.len() == todos.len()
        && state
            .todos
            .iter()
            .zip(&todos)
            .all(|(held, now)| held.content == now.content && held.status == now.status);
    if same {
        return None;
    }
    state.todos.clone_from(&todos);
    Some(todos)
}

fn load_restored_view(config: &CodingAgentConfig, id: &str) -> Result<RestoredView, AcpError> {
    let manager = SessionManager::for_project(&config.working_dir, &config.dirs);
    let mut loaded = manager.load_native_session(id).map_err(|error| {
        agent_client_protocol::util::internal_error(format!(
            "acp: cannot read restored session: {error}"
        ))
    })?;
    loaded
        .meta
        .auto_name_from_messages(&loaded.snapshot.messages);
    let title = (!loaded.meta.name.trim().is_empty()
        && (loaded.meta.user_renamed
            || loaded.meta.ai_named
            || !SessionMeta::name_needs_fallback(&loaded.meta.name, id)))
    .then_some(loaded.meta.name.clone());
    let todos = native_todos(&loaded.snapshot, &manager, id);
    // Legacy totals without an input/output split cannot seed either counter.
    let usage = loaded
        .meta
        .turn_stats
        .iter()
        .flat_map(|turn| &turn.model_usage)
        .fold((0u64, 0u64), |(input, output), usage| {
            (
                input
                    .saturating_add(usage.tokens.input)
                    .saturating_add(usage.tokens.cached_input),
                output.saturating_add(usage.tokens.output),
            )
        });
    Ok(RestoredView {
        title,
        todos,
        usage,
    })
}

pub(crate) async fn session_options(
    sessions: &Sessions,
    id: &str,
) -> Result<(RuntimeMode, Vec<SessionConfigOption>), AcpError> {
    let map = sessions.lock().await;
    let session = map.get(id).ok_or_else(|| {
        agent_client_protocol::util::internal_error("acp: session closed before reading options")
    })?;
    Ok((session.current_mode, session.config_options.clone()))
}

/// Subscribe, and take the description out of the stream.
///
/// Bounded, and never an error: a session whose agent has not said anything yet
/// advertises this channel's own commands, and the first turn that goes past a
/// `Described` fills in the rest. Events read on the way are dropped — before a
/// prompt there is no turn to report on.
async fn take_first_description(
    commands: &mpsc::UnboundedSender<AgentCommand>,
    session: &str,
    events: &Arc<Mutex<mpsc::UnboundedReceiver<AgentEvent>>>,
    catalog: &Arc<Mutex<Vec<atomcode_kernel::agent::CommandDescription>>>,
) -> VecDeque<AgentEvent> {
    let mut initial = VecDeque::new();
    // `u64::MAX`: what is wanted is the description and what happens from here,
    // not the log. This channel reports turns as they run and has no use for
    // facts that predate the connection.
    if commands
        .send(AgentCommand::Subscribe {
            session: session.to_string(),
            from: u64::MAX,
        })
        .is_err()
    {
        return initial;
    }
    let deadline = tokio::time::Instant::now() + FIRST_DESCRIPTION_WAIT;
    let mut stream = events.lock().await;
    loop {
        match tokio::time::timeout_at(deadline, stream.recv()).await {
            Ok(Some(AgentEvent::Described { description })) => {
                *catalog.lock().await = description.commands;
                return initial;
            }
            Ok(Some(event)) => initial.push_back(event),
            // Timed out, or the stream is gone: the session still works, with
            // fewer commands advertised, and neither is this to report.
            _ => return initial,
        }
    }
}

/// How long a new session waits for its agent to say what it offers. Short
/// because a client is waiting for a session id; what it buys is a first
/// advertisement that is complete rather than one correction later.
const FIRST_DESCRIPTION_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

// ── session teardown handlers ────────────────────────────────────────────────

/// Send [`AgentCommand::Cancel`] to the named session's kernel.
///
/// If `session_id` is unknown the function is a deliberate no-op — the client
/// may race a cancel against a turn that has already completed and the session
/// removed; silently ignoring that case is correct protocol behaviour.
///
/// The map lock is held only for the synchronous `.get` + `.send` pair; it is
/// released before any `await`, satisfying the hard constraint in the task brief.
pub async fn handle_cancel(sessions: &Sessions, session_id: &str) {
    let commands = {
        sessions
            .lock()
            .await
            .get(session_id)
            .map(|state| state.commands.clone())
    };
    if let Some(commands) = commands {
        let _ = commands.send(AgentCommand::Cancel);
    }
}

/// Stop the runtime and wait for its terminal so close/delete can proceed
/// after the native session lease is released.
async fn stop_and_wait(state: SessionState) {
    if let Some(turns) = &state.turns {
        turns.shutdown().await;
        return;
    }
    let _ = state.commands.send(AgentCommand::Cancel);
    let _ = state.commands.send(AgentCommand::Shutdown);
    let events = state.events.clone();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async move {
        let mut rx = events.lock().await;
        while rx.recv().await.is_some() {}
    })
    .await;
}

/// The connection has ended. Stop all its remaining sessions through the same
/// runtime-owned path as explicit close, concurrently for all sessions.
pub(crate) async fn shutdown_sessions(sessions: &Sessions) {
    let states: Vec<_> = sessions
        .lock()
        .await
        .drain()
        .map(|(_, state)| state)
        .collect();
    futures::future::join_all(states.into_iter().map(stop_and_wait)).await;
}

/// Handle a `session/close` request.
///
/// Per the protocol the agent cancels any ongoing work (as if `session/cancel`
/// were called), stops the kernel runtime, and frees the session table entry.
/// Closing an unknown session is a no-op success (the client may race a close
/// against a turn that already finished). All teardown is best-effort: a
/// session whose kernel already died must still be removed from the table.
pub async fn handle_close_session(
    sessions: &Sessions,
    session_id: &SessionId,
) -> CloseSessionResponse {
    let state = {
        let mut map = sessions.lock().await;
        map.remove(session_id.0.as_ref())
    };
    if let Some(state) = state {
        stop_and_wait(state).await;
    }
    CloseSessionResponse::new()
}

/// Complete a newly registered restore. A failed replay/response must not
/// leave a live runtime behind a failed lifecycle request. Call only after
/// registration succeeds, so a pre-existing session is never torn down.
pub(crate) async fn finish_restore<F>(
    sessions: &Sessions,
    session_id: &SessionId,
    completion: F,
) -> Result<(), AcpError>
where
    F: std::future::Future<Output = Result<(), AcpError>>,
{
    let result = completion.await;
    if result.is_err() {
        handle_close_session(sessions, session_id).await;
    }
    result
}

/// Handle a `session/delete` request over the live table AND the native
/// session catalog.
///
/// The protocol's session history is the native catalog: a live session is
/// closed first (cancel + shutdown, releasing its lease), then its persisted
/// record is removed. Deleting an unknown session is a no-op success (protocol
/// SHOULD). A session live in ANOTHER process fails closed with an explicit
/// lease-conflict error — never a remote takeover.
pub async fn handle_delete_session(
    sessions: &Sessions,
    session_id: &SessionId,
    scan: &CatalogScan,
) -> Result<DeleteSessionResponse, AcpError> {
    let native_id = native_id_from_wire(session_id).ok_or_else(|| {
        AcpError::invalid_params().data(format!("unknown session `{}`", session_id.0))
    })?;

    // 1. Tear the live session down (if present) — this releases its lease.
    let state = {
        let mut map = sessions.lock().await;
        map.remove(session_id.0.as_ref())
    };
    if let Some(state) = state {
        stop_and_wait(state).await;
    }

    // 2. Remove the persisted record. Unknown sessions are already a success
    //    (protocol SHOULD: deleting a never-existed session succeeds silently).
    let Some(entry) = scan
        .find(native_id)
        .map_err(|e| agent_client_protocol::util::internal_error(format!("catalog error: {e}")))?
    else {
        return Ok(DeleteSessionResponse::new());
    };
    let manager = SessionManager::for_project(
        &entry.working_dir,
        &atomcode_coding::config::product_dirs_from_env(),
    );
    let lease = match manager.acquire_lease(native_id) {
        Ok(lease) => lease,
        Err(SessionStoreError::SessionInUse { .. }) => {
            return Err(AcpError::invalid_params().data(atomcode_config::i18n::t(
                atomcode_config::i18n::Msg::AcpInUseDelete,
            )));
        }
        Err(e) => {
            return Err(agent_client_protocol::util::internal_error(format!(
                "lease failed: {e}"
            )));
        }
    };
    manager.delete(&lease).map_err(|e| {
        agent_client_protocol::util::internal_error(atomcode_config::i18n::t(
            atomcode_config::i18n::Msg::AcpDeleteFailed {
                error: &e.to_string(),
            },
        ))
    })?;
    Ok(DeleteSessionResponse::new())
}

/// Shared test support: stub session table builders used by the sessions,
/// discovery (session/list), and options (mode/config) test modules.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use atomcode_capabilities::session::{CatalogEntry, CatalogPresence};

    /// Build a stub session state (live channels + a silent host) without
    /// spawning a real kernel agent.
    pub(crate) fn stub_session(native_id: &str, cwd: &str) -> SessionState {
        let (commands, _cmd_rx) = mpsc::unbounded_channel();
        let (_ev_tx, events) = mpsc::unbounded_channel();
        SessionState {
            commands,
            control: Arc::new(super::SilentHost),
            events: std::sync::Arc::new(tokio::sync::Mutex::new(events)),
            front_end: FrontEnd::new(),
            turns: None,
            native_id: native_id.to_string(),
            cwd: std::path::PathBuf::from(cwd),
            current_mode: RuntimeMode::Build,
            config_options: Vec::new(),
            usage: (0, 0),
            todos: Vec::new(),
            title: None,
            additional_directories: Vec::new(),
            catalog: std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new())),
        }
    }

    /// Wire-id → cwd pairs; the native id is the wire id with the `acp-`
    /// prefix stripped, mirroring production (`acp-<native id>`).
    pub(crate) fn sessions_with(sessions: Vec<(&str, &str)>) -> Sessions {
        let map: std::collections::HashMap<String, SessionState> = sessions
            .into_iter()
            .map(|(id, cwd)| {
                let native = id.strip_prefix("acp-").unwrap_or(id);
                (id.to_string(), stub_session(native, cwd))
            })
            .collect();
        std::sync::Arc::new(tokio::sync::Mutex::new(map))
    }

    /// An empty catalog scan (the list/delete handlers read the native catalog
    /// through an injected scan so unit tests stay hermetic — no
    /// `ATOMCODE_HOME` mutation).
    pub(crate) fn empty_scan() -> CatalogScan {
        CatalogScan {
            entries: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    /// A native catalog entry for a session `id` (same shape the
    /// `SessionManager` catalog scan produces), used by the list/delete tests:
    /// a closed session with something in it.
    pub(crate) fn catalog_entry(id: &str, name: &str, cwd: &str) -> CatalogEntry {
        CatalogEntry {
            id: id.to_string(),
            name: name.to_string(),
            fork_root_id: None,
            project_bucket: "bucket".to_string(),
            working_dir: std::path::PathBuf::from(cwd),
            created_at_ms: 0,
            updated_at_ms: 0,
            message_count: 2,
            turn_count: 1,
            presence: CatalogPresence::NativeOnly,
            needs_newer_version: false,
            unindexed_conversation: false,
            origin: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    /// A goal's end reads on ACP as on the screen: `✓` for met, `⚠` for a
    /// stop the evaluator could not judge — and never the same sentence.
    #[test]
    fn a_goal_end_is_said_as_news_on_this_channel_too() {
        let met = super::goal_ended_words("测试全绿", true);
        let undecided = super::goal_ended_words("测试全绿", false);
        assert!(met.starts_with('✓') && met.contains("测试全绿"), "{met}");
        assert!(
            undecided.starts_with('⚠') && undecided.contains("测试全绿"),
            "{undecided}"
        );
        assert_ne!(met, undecided);
    }

    use super::test_support::*;
    use super::*;

    #[tokio::test]
    async fn wire_session_id_round_trips_native_ids() {
        // Wire ids are `acp-<native id>` and must round-trip so resume/delete
        // reach the single native catalog without a side table.
        assert_eq!(wire_session_id("abc-123").0.as_ref(), "acp-abc-123");
        assert_eq!(
            native_id_from_wire(&wire_session_id("abc-123")),
            Some("abc-123")
        );
        // Ids this agent did not mint are never valid resume/delete targets.
        assert_eq!(native_id_from_wire(&SessionId::new("raw-uuid")), None);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn failed_restore_completion_stops_only_target_and_releases_lease() {
        let root = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(root.path());
        let lease = manager.acquire_lease("target").unwrap();
        let sessions = sessions_with(vec![("acp-neighbor", "/neighbor")]);
        let mut state = stub_session("target", "/work");
        let (commands, mut received) = mpsc::unbounded_channel();
        let (events, receiver) = mpsc::unbounded_channel();
        state.commands = commands;
        state.events = Arc::new(Mutex::new(receiver));
        sessions.lock().await.insert("acp-target".into(), state);
        let stopped = tokio::spawn(async move {
            assert!(matches!(received.recv().await, Some(AgentCommand::Cancel)));
            assert!(matches!(
                received.recv().await,
                Some(AgentCommand::Shutdown)
            ));
            drop(lease);
            drop(events);
        });
        let expected = agent_client_protocol::util::internal_error("replay read failed");
        let expected_json = serde_json::to_value(&expected).unwrap();
        let error = finish_restore(&sessions, &SessionId::new("acp-target"), async {
            Err(expected)
        })
        .await
        .unwrap_err();
        assert_eq!(serde_json::to_value(error).unwrap(), expected_json);
        assert!(!sessions.lock().await.contains_key("acp-target"));
        assert!(sessions.lock().await.contains_key("acp-neighbor"));
        let reacquired = manager
            .acquire_lease("target")
            .expect("stop releases lease before returning");
        stopped.await.unwrap();
        drop(reacquired);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn replay_read_failure_releases_real_runtime_for_retry() {
        use crate::acp::dispatch::{handle_resume_session, spawn_and_register_session};
        use crate::acp::engine::EngineConfig;
        use atomcode_capabilities::ProductDirs;
        use atomcode_coding::{CodingProviderFactory, ProviderBuildError, SessionMode};
        use atomcode_kernel::provider::LlmProvider;

        struct NoRequests;
        impl CodingProviderFactory for NoRequests {
            fn build(
                &self,
                _: &CodingAgentConfig,
                _: Option<&str>,
            ) -> Result<Arc<dyn LlmProvider>, ProviderBuildError> {
                Ok(Arc::new(atomcode_kernel::testkit::MockProvider::new(
                    vec![],
                )))
            }
        }
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(home.path(), ".restore-test");
        let engine = EngineConfig::from_coding_config(CodingAgentConfig::new(
            "test-key",
            "http://127.0.0.1:1",
            "stub",
            cwd.path(),
            dirs.clone(),
        ));
        let provider: Arc<dyn CodingProviderFactory> = Arc::new(NoRequests);
        let sessions = sessions_with(vec![]);
        let id = spawn_and_register_session(
            &engine,
            Some(provider.clone()),
            &sessions,
            cwd.path().into(),
            &[],
            vec![],
            vec![],
            SessionMode::Fresh,
        )
        .await
        .unwrap();
        handle_close_session(&sessions, &id).await;
        let native_id = native_id_from_wire(&id).unwrap();
        let manager = SessionManager::for_project(cwd.path(), &dirs);
        let scan = SessionManager::scan_all(&dirs);
        handle_resume_session(
            &engine,
            Some(provider.clone()),
            &sessions,
            &id,
            cwd.path().into(),
            &[],
            vec![],
            vec![],
            &scan,
        )
        .await
        .unwrap();
        assert!(
            manager.acquire_lease(native_id).is_err(),
            "resumed runtime holds lease"
        );

        // Fault only this test's event file AFTER successful runtime restore.
        // Preserve its contents to verify retry against the same native history.
        let events = manager.events_path(native_id).unwrap();
        let saved = events.with_extension("fault-backup");
        let bytes = std::fs::read(&events).unwrap();
        std::fs::rename(&events, &saved).unwrap();
        let result = finish_restore(&sessions, &id, async {
            manager.load_events(native_id).map(|_| ()).map_err(|e| {
                agent_client_protocol::util::internal_error(format!("replay read: {e}"))
            })
        })
        .await;
        assert!(result.unwrap_err().to_string().contains("replay read"));
        assert!(!sessions.lock().await.contains_key(id.0.as_ref()));
        let lease = manager
            .acquire_lease(native_id)
            .expect("failed replay stopped actual runtime");
        drop(lease);
        std::fs::rename(&saved, &events).unwrap();
        assert_eq!(std::fs::read(&events).unwrap(), bytes);
        handle_resume_session(
            &engine,
            Some(provider),
            &sessions,
            &id,
            cwd.path().into(),
            &[],
            vec![],
            vec![],
            &scan,
        )
        .await
        .expect("same session can retry");
        assert!(sessions.lock().await.contains_key(id.0.as_ref()));
        handle_close_session(&sessions, &id).await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn successful_restore_completion_keeps_target_live() {
        let sessions = sessions_with(vec![("acp-target", "/work")]);
        finish_restore(&sessions, &SessionId::new("acp-target"), async { Ok(()) })
            .await
            .unwrap();
        assert!(sessions.lock().await.contains_key("acp-target"));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn disconnected_sessions_stop_concurrently_with_a_bounded_wait() {
        let sessions = sessions_with(vec![]);
        let mut receivers = Vec::new();
        let mut held_senders = Vec::new();
        for id in ["one", "two"] {
            let mut state = stub_session(id, "/work");
            let (commands, receiver) = mpsc::unbounded_channel();
            let (events, event_receiver) = mpsc::unbounded_channel();
            state.commands = commands;
            state.events = Arc::new(Mutex::new(event_receiver));
            receivers.push(receiver);
            held_senders.push(events);
            sessions.lock().await.insert(format!("acp-{id}"), state);
        }
        let started = tokio::time::Instant::now();
        shutdown_sessions(&sessions).await;
        let elapsed = started.elapsed();
        assert!(
            elapsed >= std::time::Duration::from_secs(5),
            "must await teardown"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(6),
            "must not multiply timeout per session: {elapsed:?}"
        );
        assert!(sessions.lock().await.is_empty());
        for mut receiver in receivers {
            assert!(matches!(receiver.try_recv(), Ok(AgentCommand::Cancel)));
            assert!(matches!(receiver.try_recv(), Ok(AgentCommand::Shutdown)));
        }
        drop(held_senders);
    }

    #[tokio::test]
    async fn close_removes_session_and_shuts_down_runtime() {
        let sessions = sessions_with(vec![("acp-1", "/work-a"), ("acp-2", "/work-b")]);

        let resp = handle_close_session(&sessions, &SessionId::new("acp-1")).await;
        serde_json::to_value(&resp).unwrap(); // response is serializable (empty)

        assert!(
            sessions.lock().await.get("acp-1").is_none(),
            "session removed"
        );
        assert!(
            sessions.lock().await.get("acp-2").is_some(),
            "other session untouched"
        );
    }

    #[tokio::test]
    async fn close_unknown_session_is_success_noop() {
        let sessions = sessions_with(vec![("acp-1", "/work")]);
        let resp = handle_close_session(&sessions, &SessionId::new("acp-missing")).await;
        serde_json::to_value(&resp).unwrap();
        assert!(sessions.lock().await.get("acp-1").is_some());
    }

    #[tokio::test]
    async fn delete_removes_session_like_close() {
        let sessions = sessions_with(vec![("acp-1", "/work-a"), ("acp-2", "/work-b")]);

        let resp = handle_delete_session(&sessions, &SessionId::new("acp-2"), &empty_scan())
            .await
            .unwrap();
        serde_json::to_value(&resp).unwrap();

        assert!(
            sessions.lock().await.get("acp-2").is_none(),
            "session deleted"
        );
        assert!(
            sessions.lock().await.get("acp-1").is_some(),
            "other session untouched"
        );
    }

    #[tokio::test]
    async fn delete_unknown_session_is_success_noop() {
        // Protocol SHOULD: deleting a never-existing session succeeds silently.
        let sessions = sessions_with(vec![("acp-1", "/work")]);
        let resp = handle_delete_session(&sessions, &SessionId::new("acp-missing"), &empty_scan())
            .await
            .unwrap();
        serde_json::to_value(&resp).unwrap();
        assert!(sessions.lock().await.get("acp-1").is_some());
    }

    #[tokio::test]
    async fn delete_rejects_non_acp_wire_ids() {
        let sessions = sessions_with(vec![("acp-1", "/work")]);
        let err = handle_delete_session(&sessions, &SessionId::new("raw-uuid"), &empty_scan())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unknown session"));
    }

    /// `session/cancel` stops the turn through the handle protocol.
    ///
    /// It used to reach into the product runtime's own control channel. What it
    /// sends now is `AgentCommand::Cancel` — the same command the full-screen
    /// UI sends for the same gesture, which is the point of 6.3: one way to
    /// stop a turn, not one per front end.
    #[tokio::test]
    async fn cancel_sends_the_contracts_cancel() {
        let (commands, mut sent) = mpsc::unbounded_channel();
        let (_ev_tx, events) = mpsc::unbounded_channel();
        let state = SessionState {
            commands,
            control: Arc::new(super::SilentHost),
            events: std::sync::Arc::new(tokio::sync::Mutex::new(events)),
            front_end: FrontEnd::new(),
            turns: None,
            native_id: "test-native".to_string(),
            cwd: std::path::PathBuf::from("/work"),
            current_mode: RuntimeMode::Build,
            config_options: Vec::new(),
            usage: (0, 0),
            todos: Vec::new(),
            title: None,
            additional_directories: Vec::new(),
            catalog: std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new())),
        };
        let sessions: Sessions =
            std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
        sessions.lock().await.insert("acp-1".into(), state);

        handle_cancel(&sessions, "acp-1").await;

        assert!(matches!(sent.recv().await, Some(AgentCommand::Cancel)));
    }

    #[tokio::test]
    async fn cancel_unknown_session_is_noop() {
        // Cancelling a session that doesn't exist must not panic or return an error.
        let sessions: Sessions =
            std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
        handle_cancel(&sessions, "acp-nonexistent").await; // must not panic
    }

    #[test]
    fn validate_additional_directories_accepts_absolute_rejects_relative() {
        // Spelled the way this host spells paths: `/home/user/shared-lib` is not absolute
        // on Windows, so the fixture would assert the opposite of what it means.
        let absolute = vec![
            std::path::PathBuf::from(if cfg!(windows) {
                r"C:\home\user\shared-lib"
            } else {
                "/home/user/shared-lib"
            }),
            std::path::PathBuf::from(if cfg!(windows) {
                r"C:\scratch"
            } else {
                "/tmp/scratch"
            }),
        ];
        assert!(validate_additional_directories(&absolute).is_ok());

        let mixed = vec![
            std::path::PathBuf::from(if cfg!(windows) { r"C:\abs" } else { "/abs" }),
            std::path::PathBuf::from("rel"),
        ];
        let err = validate_additional_directories(&mixed).unwrap_err();
        assert!(
            err.to_string().contains("absolute paths"),
            "relative entry must be rejected: {err}"
        );

        let empty: Vec<std::path::PathBuf> = Vec::new();
        assert!(validate_additional_directories(&empty).is_ok());
    }

    #[test]
    fn next_message_id_increments_from_the_shared_counter() {
        let counter = std::sync::atomic::AtomicU64::new(0);
        assert_eq!(next_message_id(&counter), "m1");
        assert_eq!(next_message_id(&counter), "m2");
        assert_eq!(next_message_id(&counter), "m3");
    }

    #[test]
    fn derive_title_uses_first_real_prompt() {
        assert_eq!(
            derive_title("Fix the login bug\nand add tests").as_deref(),
            Some("Fix the login bug")
        );
        assert_eq!(derive_title("   \n  "), None, "blank prompt never titles");
        assert_eq!(derive_title(""), None, "empty prompt never titles");
    }

    #[test]
    fn derive_title_skips_unknown_slash_commands_but_keeps_paths() {
        // An unknown slash command that fell through to the kernel must not
        // become the session title.
        assert_eq!(derive_title("/nope do the thing"), None);
        assert_eq!(derive_title("/foo"), None);
        assert_eq!(
            derive_title("  /bar baz"),
            None,
            "leading space still a command"
        );
        // A leading filesystem path is real content and still titles.
        assert_eq!(
            derive_title("/usr/bin/x is missing").as_deref(),
            Some("/usr/bin/x is missing")
        );
        // A bare slash or non-identifier after the slash is not command-shaped.
        assert_eq!(derive_title("/ and then").as_deref(), Some("/ and then"));
        assert_eq!(
            derive_title("/123 numbers").as_deref(),
            Some("/123 numbers")
        );
    }

    #[test]
    fn derive_title_skips_attached_files() {
        let file = crate::acp::dispatch::embedded_text("file:///p/main.py", "import os\n");
        assert_eq!(
            derive_title(&format!("{file}fix the import")).as_deref(),
            Some("fix the import")
        );
        assert_eq!(
            derive_title(&file),
            None,
            "an attachment alone never titles"
        );
    }

    #[test]
    fn derive_title_normalizes_control_chars_and_truncates() {
        let noisy = format!("line one\nline two{}\u{1b}[31mred", 'x');
        let title = derive_title(&noisy).unwrap();
        assert_eq!(title, "line one");
        assert!(!title.contains('\u{1b}'), "control chars are not kept");

        let long = "a".repeat(100);
        let title = derive_title(&long).unwrap();
        assert_eq!(title.chars().count(), 40, "title is capped at 40 chars");
    }
}
