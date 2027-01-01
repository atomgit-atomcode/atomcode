//! `POST /command`: 无状态斜杠命令执行器（对已持久化会话/记忆施加一次性变更）。
use atomcode_config::i18n::{t as pt, Msg as PMsg};
use axum::{extract::State, response::IntoResponse, Json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::AppState;
use atomcode_capabilities::memory::MemoryStore;
#[cfg(test)]
use atomcode_capabilities::session::SessionMeta as NativeSessionMeta;
use atomcode_capabilities::session::{
    LoadedSession, SessionLease as NativeSessionLease, SessionManager as NativeSessionManager,
    SessionStoreError,
};

#[derive(serde::Serialize)]
pub(crate) struct CostModelResult {
    provider: String,
    model: String,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
}

#[derive(serde::Deserialize)]
pub(crate) struct CommandReq {
    pub command: String,
    #[serde(default)]
    pub arg: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub project_hash: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
}

#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum CommandResult {
    Fork {
        session_id: String,
        source_id: String,
        warning: Option<String>,
    },
    Quality {
        text: String,
    },
    Undo {
        undone: usize,
    },
    Remember {
        scope: String,
        text: String,
    },
    MemoryAction {
        text: String,
    },
    Forget {
        removed: Vec<String>,
        text: String,
    },
    Memory {
        global: Vec<String>,
        project: Vec<String>,
        local: Vec<String>,
        text: String,
    },
    Context {
        used_tokens: usize,
        total_messages: usize,
        ctx_window: usize,
        utilization: f32,
        ctx_name: String,
    },
    Compact {
        #[serde(skip_serializing_if = "Option::is_none")]
        diagnostic: Option<String>,
        /// Said beside the result: which model wrote the summary instead, and why.
        #[serde(skip_serializing_if = "Option::is_none")]
        notice: Option<String>,
        applied: bool,
        removed_messages: usize,
        before_tokens: usize,
        after_tokens: usize,
        /// Stopped through `/chat/stop`; the history is as it was.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        stopped: bool,
    },
    Whoami {
        logged_in: bool,
        username: Option<String>,
        name: Option<String>,
        email: Option<String>,
    },
    Status {
        logged_in: bool,
        username: Option<String>,
        provider: String,
        model: String,
        working_dir: String,
        config_path: String,
        text: String,
    },
    Config {
        path: String,
        provider: String,
    },
    Diff {
        stat: String,
    },
    Cost {
        total_tokens: usize,
        turn_count: usize,
        models: Vec<CostModelResult>,
        unattributed_tokens: u64,
    },
    Todo {
        items: Vec<TodoItemJson>,
    },
    Error {
        message: String,
    },
}

#[derive(serde::Serialize)]
pub(crate) struct TodoItemJson {
    pub status: String,
    pub content: String,
}

struct NativeCommandSession {
    manager: NativeSessionManager,
    lease: NativeSessionLease,
    loaded: LoadedSession,
}

fn command_project_bucket(
    working_dir: &std::path::Path,
    project_hash: Option<&str>,
) -> anyhow::Result<String> {
    let bucket = project_hash.map(str::to_owned).unwrap_or_else(|| {
        NativeSessionManager::project_hash(
            working_dir,
            &atomcode_coding::config::product_dirs_from_env(),
        )
    });
    if bucket.len() != 16 || !bucket.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        anyhow::bail!(pt(PMsg::WebInvalidProjectSessionBucket))
    }
    Ok(bucket)
}

fn load_native_command_session(
    working_dir: &std::path::Path,
    project_hash: Option<&str>,
    id: &str,
) -> anyhow::Result<Option<NativeCommandSession>> {
    let bucket = command_project_bucket(working_dir, project_hash)?;
    let manager = NativeSessionManager::with_root(
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env())
            .join(bucket),
    );
    let has_existing = [
        manager.meta_path(id)?,
        manager.snapshot_path(id)?,
        manager.legacy_path(id)?,
    ]
    .iter()
    .any(|path| path.exists());
    if !has_existing {
        return Ok(None);
    }
    let lease = manager.acquire_lease(id)?;
    crate::legacy_convert::ensure_native(&manager, &lease)?;
    // A session's content is its log (`docs/adr/0024`): one stored as a
    // snapshot becomes one here, once, and every change below is a fact.
    manager.open_as_events(&lease)?;
    let loaded = manager.load_native_session(id)?;
    Ok(Some(NativeCommandSession {
        manager,
        lease,
        loaded,
    }))
}

fn load_command_session_view(
    working_dir: &std::path::Path,
    project_hash: Option<&str>,
    id: &str,
) -> anyhow::Result<crate::legacy_convert::CatalogSessionView> {
    Ok(load_command_session(working_dir, project_hash, id)?.0)
}

/// The view, and the log it was read from where it has one.
fn load_command_session(
    working_dir: &std::path::Path,
    project_hash: Option<&str>,
    id: &str,
) -> anyhow::Result<(
    crate::legacy_convert::CatalogSessionView,
    crate::legacy_convert::SessionLog,
)> {
    let bucket = command_project_bucket(working_dir, project_hash)?;
    crate::legacy_convert::load_catalog_session_in_project(&bucket, id)?.ok_or_else(|| {
        anyhow::anyhow!(atomcode_i18n::product::t(
            atomcode_i18n::product::Msg::DaemonSessionNotFound { id }
        ))
    })
}

fn exec_native_undo(session: NativeCommandSession, arg: &str) -> anyhow::Result<CommandResult> {
    let expected_snapshot = session.loaded.snapshot;
    let available = expected_snapshot
        .messages
        .iter()
        .filter(|message| {
            message.role == atomcode_kernel::message::Role::User && !message.synthetic
        })
        .count();
    if available == 0 {
        return Ok(CommandResult::Undo { undone: 0 });
    }
    let target = arg.trim().parse::<usize>().ok();
    let events = session.manager.load_events(session.lease.id())?;
    let undo =
        atomcode_coding::runtime::undo_snapshot_to_prompt(&expected_snapshot, &events, target)?;
    let target = undo.snapshot.messages.clone();
    let manager = &session.manager;
    let lease = &session.lease;
    manager.commit_event_change(
        lease,
        |log| {
            if log.snapshot != expected_snapshot {
                return Err(SessionStoreError::Corrupt {
                    kind: "session mutation",
                    message: pt(PMsg::WebSessionSnapshotChangedWhilePreparingUndo).into(),
                });
            }
            let plan = log.plan_conversation_change(
                &target,
                &undo.taken_back,
                u64::try_from(atomcode_capabilities::session::now_ms()).unwrap_or(0),
            );
            Ok(((plan.visible_turns(), plan.message_count()), plan.change))
        },
        |(visible, message_count), meta, presentation| {
            // Undone, and paid for all the same.
            let _ = meta.archive_turn_stats_where(|stat| {
                stat.position_valid && stat.turn_id != 0 && !visible.contains(&stat.turn_id)
            });
            let surviving_turn_ids: std::collections::BTreeSet<_> = meta
                .turn_stats
                .iter()
                .filter_map(|stat| {
                    (stat.position_valid && stat.turn_id != 0).then_some(stat.turn_id)
                })
                .collect();
            presentation.retain_turns(&surviving_turn_ids);
            meta.message_count = message_count;
            meta.turn_count =
                u32::try_from(meta.turn_stats.len()).map_err(|_| SessionStoreError::TooLarge {
                    kind: "session turn stats",
                    limit: u32::MAX as usize,
                    actual: meta.turn_stats.len(),
                })?;
            meta.updated_at = atomcode_capabilities::session::now_ms();
            Ok(())
        },
    )?;
    Ok(CommandResult::Undo {
        undone: undo
            .prompts_before
            .saturating_sub(undo.target_n.saturating_sub(1)),
    })
}

/// `facts` were decided on a log that ended at `last`.
fn commit_native_compaction(
    session: NativeCommandSession,
    last: Option<atomcode_kernel::session::SeqNo>,
    facts: Vec<atomcode_kernel::session::SessionEvent>,
) -> anyhow::Result<()> {
    let manager = &session.manager;
    let lease = &session.lease;
    manager.commit_event_change(
        lease,
        |log| {
            if log.events.last().map(|logged| logged.seq) != last {
                return Err(SessionStoreError::Corrupt {
                    kind: "session mutation",
                    message: pt(PMsg::WebSessionLogChangedWhilePreparingCompaction).into(),
                });
            }
            let plan = log.plan_facts(
                facts.clone(),
                u64::try_from(atomcode_capabilities::session::now_ms()).unwrap_or(0),
            );
            Ok(((plan.visible_turns(), plan.message_count()), plan.change))
        },
        |(visible, message_count), meta, presentation| {
            let _ = meta.archive_turn_stats_where(|stat| {
                stat.position_valid && stat.turn_id != 0 && !visible.contains(&stat.turn_id)
            });
            let surviving_turn_ids: std::collections::BTreeSet<_> = meta
                .turn_stats
                .iter()
                .filter_map(|stat| {
                    (stat.position_valid && stat.turn_id != 0).then_some(stat.turn_id)
                })
                .collect();
            presentation.retain_turns(&surviving_turn_ids);
            meta.message_count = message_count;
            meta.turn_count =
                u32::try_from(meta.turn_stats.len()).map_err(|_| SessionStoreError::TooLarge {
                    kind: "session turn stats",
                    limit: u32::MAX as usize,
                    actual: meta.turn_stats.len(),
                })?;
            meta.updated_at = atomcode_capabilities::session::now_ms();
            Ok(())
        },
    )?;
    Ok(())
}

async fn exec_native_compact(
    provider_name: Option<&str>,
    arg: &str,
    session: NativeCommandSession,
    working_dir: &std::path::Path,
    telemetry: Arc<atomcode_telemetry::Telemetry>,
) -> anyhow::Result<CommandResult> {
    let config =
        atomcode_config::config::Config::load(&atomcode_config::config::Config::default_path())?;
    let resolved = crate::live_api::resolve_provider_name(&config, provider_name);
    // Validate the provider up front for a clean error (the old core path did
    // `providers.get(...).ok_or("Provider not found")`); without this a missing
    // key surfaces as a murkier build/network failure deeper in.
    if !config.selection_exists(&resolved) {
        anyhow::bail!(pt(PMsg::WebProviderNotFound4 {
            resolved: &resolved.to_string()
        }));
    }

    // Build the summarizing provider via the SAME native chain `/chat` uses
    // (chat_runtime_config → coding_config_from_runtime → coding_provider_factory().build),
    // yielding a kernel-native `LlmProvider` directly — no core provider, no adapter.
    // `build` may do blocking auth I/O (gateway token), so run it off the async runtime.
    let coding_cfg = crate::kernel_runtime::coding_config_from_runtime(
        &crate::live_api::chat_runtime_config(&config, &resolved, working_dir, telemetry),
    );
    let stub_recent_budget = coding_cfg
        .compact_stub_recent_budget
        .map(|limit| limit as usize);
    // The summary is a paid call like any other, and `/cost` counts it.
    let billed = Arc::new(NativeSessionManager::with_root(session.manager.root()));
    let usage = atomcode_capabilities::session::DetachedUsageRecorder::new(
        billed.clone(),
        session.lease.id(),
        &coding_cfg.provider_name,
        &coding_cfg.model,
    );
    // `[compaction].summary_model`, built and billed as the running session's is.
    let named = coding_cfg
        .compact_summary_model
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    let factory = crate::runtime_host::coding_provider_factory();
    let (provider, named) = tokio::task::spawn_blocking(move || {
        let named = named.map(|id| {
            let build = atomcode_coding::provider_factory::resolve_subagent_model_thunk(
                factory.clone(),
                &coding_cfg,
                &config,
            );
            let built = build(&id);
            (id, built)
        });
        (factory.build(&coding_cfg, None), named)
    })
    .await
    .map_err(|e| {
        anyhow::anyhow!(pt(PMsg::WebProviderBuildTaskPanicked {
            error: &e.to_string()
        }))
    })?;
    let provider = provider.map_err(|e| {
        anyhow::anyhow!(pt(PMsg::WebProviderConstructionFailed {
            error: &e.to_string()
        }))
    })?;
    let provider = Arc::new(atomcode_capabilities::session::UsageRecordingProvider::new(
        provider, usage,
    ));
    // `None` inside: the model named is the one the conversation runs on.
    let summary_model = named.and_then(|(id, built)| {
        let built = built.transpose()?.map(|named| {
            let usage = atomcode_capabilities::session::DetachedUsageRecorder::new(
                billed,
                session.lease.id(),
                &id,
                named.model_name(),
            );
            Arc::new(atomcode_capabilities::session::UsageRecordingProvider::new(
                named, usage,
            )) as Arc<dyn atomcode_kernel::provider::LlmProvider>
        });
        Some((id, built))
    });

    let events = session.manager.load_events(session.lease.id())?;
    let last = events.last().map(|logged| logged.seq);
    let compacted = atomcode_coding::runtime::compact_log(
        session.lease.id(),
        events,
        provider,
        (!arg.trim().is_empty()).then(|| arg.trim().to_string()),
        stub_recent_budget,
        summary_model,
    )
    .await;
    if compacted.outcome.committed {
        commit_native_compaction(session, last, compacted.facts)?;
    }
    Ok(CommandResult::Compact {
        diagnostic: compacted.outcome.diagnostic_message(),
        notice: compacted.notice,
        applied: compacted.outcome.committed,
        removed_messages: compacted.outcome.removed_messages,
        before_tokens: compacted.outcome.estimated_tokens_before,
        after_tokens: compacted.outcome.estimated_tokens_after,
        stopped: false,
    })
}

async fn exec_fork(
    working_dir: &Path,
    project_hash: Option<&str>,
    session_id: Option<&str>,
    arg: &str,
) -> anyhow::Result<CommandResult> {
    anyhow::ensure!(
        arg.trim().is_empty(),
        "{}",
        atomcode_i18n::product::t(atomcode_i18n::product::Msg::ForkUsage)
    );
    let source = session_id.ok_or_else(|| {
        anyhow::anyhow!(atomcode_i18n::product::t(
            atomcode_i18n::product::Msg::ForkSessionIdRequired
        ))
    })?;
    if let Ok(binding) = crate::native_live::binding() {
        if binding.session_id == source {
            let result = crate::native_live::fork_session(&binding)
                .await
                .map_err(|e| {
                    tracing::warn!(error = ?e, "session fork refused");
                    use crate::live_hub::HubError;
                    let message = match e {
                        HubError::ActiveTurn => {
                            atomcode_i18n::product::t(atomcode_i18n::product::Msg::ForkBusy)
                                .into_owned()
                        }
                        HubError::StaleBinding
                        | HubError::StaleEvent
                        | HubError::RuntimeGenerationChanged { .. } => {
                            atomcode_i18n::product::t(atomcode_i18n::product::Msg::ForkStaleBinding)
                                .into_owned()
                        }
                        HubError::RuntimeRejected(reason) => {
                            atomcode_i18n::product::t(atomcode_i18n::product::Msg::ForkRejected {
                                reason: &reason,
                            })
                            .into_owned()
                        }
                        _ => {
                            atomcode_i18n::product::t(atomcode_i18n::product::Msg::ForkUnavailable)
                                .into_owned()
                        }
                    };
                    anyhow::anyhow!(message)
                })?;
            return Ok(CommandResult::Fork {
                session_id: result.changed.session_id.ok_or_else(|| {
                    anyhow::anyhow!(atomcode_i18n::product::t(
                        atomcode_i18n::product::Msg::ForkSessionIdentityMissing
                    ))
                })?,
                source_id: source.into(),
                warning: result.projection_error.map(|e| {
                    tracing::warn!(error = ?e, "fork committed but live projection failed");
                    atomcode_i18n::product::t(atomcode_i18n::product::Msg::ForkProjectionWarning)
                        .into_owned()
                }),
            });
        }
    }
    // A standalone stored conversation has no live owner. Acquire its source
    // lease before copying. When another runtime holds it, explicitly branch
    // its committed state without modifying the source or acquiring its lease.
    let native = match load_native_command_session(working_dir, project_hash, source) {
        Ok(native) => native,
        Err(busy) if is_session_in_use(&busy) => {
            return fork_held_session(working_dir, project_hash, source, busy)
        }
        Err(error) => return Err(error),
    }
    .ok_or_else(|| {
        anyhow::anyhow!(atomcode_i18n::product::t(
            atomcode_i18n::product::Msg::ForkSessionNotFound
        ))
    })?;
    let id = uuid::Uuid::new_v4().to_string();
    let (_, _lease) = native.manager.branch_native_session(
        &native.lease,
        &id,
        atomcode_capabilities::session::now_ms(),
    )?;
    Ok(CommandResult::Fork {
        session_id: id,
        source_id: source.into(),
        warning: None,
    })
}

fn is_session_in_use(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<atomcode_capabilities::session::SessionStoreError>(),
        Some(atomcode_capabilities::session::SessionStoreError::SessionInUse { .. })
    )
}

/// Fork a session another runtime holds without taking its lease.
///
/// Caught mid legacy convergence (or just deleted) the copy cannot be read;
/// that stays the familiar "in use" refusal rather than an internal error.
fn fork_held_session(
    working_dir: &Path,
    project_hash: Option<&str>,
    source: &str,
    busy: anyhow::Error,
) -> anyhow::Result<CommandResult> {
    use atomcode_capabilities::session::SessionStoreError;
    let bucket = command_project_bucket(working_dir, project_hash)?;
    let manager = NativeSessionManager::with_root(
        NativeSessionManager::sessions_root(&atomcode_coding::config::product_dirs_from_env())
            .join(bucket),
    );
    let id = uuid::Uuid::new_v4().to_string();
    match manager.branch_committed_session(source, &id, atomcode_capabilities::session::now_ms()) {
        Ok(_) => Ok(CommandResult::Fork {
            session_id: id,
            source_id: source.into(),
            warning: None,
        }),
        Err(SessionStoreError::OwnershipConflict { .. } | SessionStoreError::NotFound { .. }) => {
            Err(busy)
        }
        Err(error) => Err(error.into()),
    }
}

fn exec_undo(
    working_dir: &Path,
    session_id: Option<&str>,
    arg: &str,
    project_hash: Option<&str>,
) -> anyhow::Result<CommandResult> {
    let sid = session_id.ok_or_else(|| anyhow::anyhow!(pt(PMsg::WebSessionIdRequiredUndo)))?;
    let native = load_native_command_session(working_dir, project_hash, sid)?.ok_or_else(|| {
        anyhow::anyhow!(pt(PMsg::WebSessionNotFound {
            sid: &format!("{:?}", sid)
        }))
    })?;
    exec_native_undo(native, arg)
}

/// The context size a session stored without a log last reported: what the
/// provider counted, kept on the answer it came with.
fn last_reading(messages: &[atomcode_kernel::message::Message]) -> u32 {
    messages
        .iter()
        .rev()
        .filter_map(|m| m.meta.as_ref())
        .map(|meta| meta.used_tokens)
        .find(|used| *used > 0)
        .unwrap_or(0)
}

async fn exec_context(
    working_dir: &std::path::Path,
    project_hash: Option<&str>,
    session_id: Option<&str>,
    provider: Option<&str>,
) -> anyhow::Result<CommandResult> {
    let sid = session_id.ok_or_else(|| anyhow::anyhow!(pt(PMsg::WebSessionIdRequiredContext)))?;
    let (session, log) = load_command_session(working_dir, project_hash, sid)?;
    // Report the SAME context the live (native) turn tracks, off the same log:
    // what the provider counted of the last request that still stands, less what
    // was taken out since, projected onto the CURRENT provider window. No parallel
    // tool assembly (which diverged from the native turn's actual tools/prompt and
    // produced misleading per-zone numbers).
    let config =
        atomcode_config::config::Config::load(&atomcode_config::config::Config::default_path())?;
    let resolved = crate::live_api::resolve_provider_name(&config, provider);
    let provider_config = config
        .provider_config_for_selection(&resolved)
        .ok_or_else(|| {
            anyhow::anyhow!(pt(PMsg::WebProviderNotFound4 {
                resolved: &resolved.to_string()
            }))
        })?;
    let ctx_window = provider_config.context_window as u32;
    let used_tokens = match &log {
        Some(events) => atomcode_kernel::session::context_tokens(events),
        None => last_reading(&session.snapshot.messages),
    };
    let utilization = if ctx_window > 0 {
        used_tokens as f32 / ctx_window as f32
    } else {
        0.0
    };
    Ok(CommandResult::Context {
        used_tokens: used_tokens as usize,
        total_messages: session.snapshot.messages.len(),
        ctx_window: ctx_window as usize,
        utilization,
        ctx_name: provider_config.model.clone(),
    })
}

/// Stateless memory uses the same syntax and mutator as the live command catalog.
/// Keep original response kinds for original requests; new actions carry text.
async fn exec_memory_command(
    working_dir: &Path,
    command: &str,
    arg: &str,
    dirs: atomcode_capabilities::ProductDirs,
) -> anyhow::Result<CommandResult> {
    use atomcode_kernel::tool::{ProgressSink, Tool, ToolContext};
    let base = match command {
        "remember" => "remember",
        "forget" => "forget",
        _ => "list",
    };
    let input =
        atomcode_capabilities::memory::input::parse(base, arg).map_err(anyhow::Error::msg)?;
    let action = input.call["action"].as_str().unwrap();
    let tool = atomcode_capabilities::tools::MemoryTool::new(dirs.clone());
    // Keyword deletion keeps its own result kind: the strings it removed.
    if let ("forget", Some(keyword)) = (action, input.call["keyword"].as_str()) {
        let done = tool
            .forget(keyword, input.call["scope"].as_str(), working_dir)
            .map_err(|failed| anyhow::anyhow!(failed.describe()))?;
        return Ok(CommandResult::Forget {
            text: done.describe(keyword),
            removed: done.removed.into_iter().map(|(_, entry)| entry).collect(),
        });
    }
    let result = tool
        .execute(
            &input.call.to_string(),
            &ToolContext {
                working_dir: working_dir.into(),
                cancel: tokio_util::sync::CancellationToken::new(),
                progress: ProgressSink::noop(),
                requester: None,
            },
        )
        .await;
    if result.is_error {
        anyhow::bail!("{}", result.content);
    }
    if action == "remember" {
        return Ok(CommandResult::Remember {
            scope: input.call["scope"].as_str().unwrap_or("project").into(),
            text: result.content,
        });
    }
    if action == "list" && input.call.as_object().unwrap().len() == 1 {
        // Compatibility arrays retain the old active-content projection;
        // the shared tool above validated and rendered the complete records.
        return Ok(CommandResult::Memory {
            global: MemoryStore::global(dirs.user()).load(),
            project: MemoryStore::project(&dirs.project(working_dir)).load(),
            local: MemoryStore::local(&dirs.project(working_dir)).load(),
            text: result.content,
        });
    }
    Ok(CommandResult::MemoryAction {
        text: result.content,
    })
}

async fn exec_compact(
    working_dir: &std::path::Path,
    project_hash: Option<&str>,
    session_id: Option<&str>,
    provider: Option<&str>,
    arg: &str,
    telemetry: Arc<atomcode_telemetry::Telemetry>,
    compactions: &RunningCompactions,
) -> anyhow::Result<CommandResult> {
    let sid = session_id.ok_or_else(|| anyhow::anyhow!(pt(PMsg::WebSessionIdRequiredCompact)))?;
    let native = load_native_command_session(working_dir, project_hash, sid)?.ok_or_else(|| {
        anyhow::anyhow!(pt(PMsg::WebSessionNotFound {
            sid: &format!("{:?}", sid)
        }))
    })?;
    // Registered once the session's lease is held, so there is one per session.
    let running = compactions.start(sid);
    // The commit runs after the last await, in one piece: a stop comes before it
    // and nothing is written, or comes too late and all of it is.
    tokio::select! {
        biased;
        _ = running.stop.cancelled() => Ok(CommandResult::Compact {
            diagnostic: None,
            notice: None,
            applied: false,
            removed_messages: 0,
            before_tokens: 0,
            after_tokens: 0,
            stopped: true,
        }),
        result = exec_native_compact(provider, arg, native, working_dir, telemetry) => result,
    }
}

/// The `/command` compactions under way, by session, so `/chat/stop` can end one.
#[derive(Clone, Default)]
pub(crate) struct RunningCompactions(Arc<std::sync::Mutex<HashMap<String, CancellationToken>>>);

struct RunningCompaction<'a> {
    owner: &'a RunningCompactions,
    session: String,
    stop: CancellationToken,
}

impl RunningCompactions {
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, CancellationToken>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn start(&self, session: &str) -> RunningCompaction<'_> {
        let stop = CancellationToken::new();
        self.sessions().insert(session.to_string(), stop.clone());
        RunningCompaction {
            owner: self,
            session: session.to_string(),
            stop,
        }
    }

    /// Whether `session` had a compaction to stop.
    pub(crate) fn stop(&self, session: &str) -> bool {
        let running = self.sessions().get(session).cloned();
        running.is_some_and(|stop| {
            stop.cancel();
            true
        })
    }
}

impl Drop for RunningCompaction<'_> {
    fn drop(&mut self) {
        self.owner.sessions().remove(&self.session);
    }
}

fn exec_whoami() -> anyhow::Result<CommandResult> {
    match atomcode_auth::get_stored_auth(atomcode_coding::config::product_dirs_from_env().user()) {
        Some(auth) => Ok(CommandResult::Whoami {
            logged_in: true,
            username: Some(auth.user.username),
            name: auth.user.name,
            email: auth.user.email,
        }),
        None => Ok(CommandResult::Whoami {
            logged_in: false,
            username: None,
            name: None,
            email: None,
        }),
    }
}

fn exec_config() -> anyhow::Result<CommandResult> {
    let path = atomcode_config::config::Config::default_path();
    let provider = atomcode_config::config::Config::load(&path)
        .map(|c| c.default_provider)
        .unwrap_or_default();
    Ok(CommandResult::Config {
        path: path.display().to_string(),
        provider,
    })
}

fn exec_diff(working_dir: &std::path::Path) -> anyhow::Result<CommandResult> {
    // No console-window flash for git when spawned from the console-less daemon
    // on Windows (no-op elsewhere). Mirrors capabilities' own tool spawns.
    let mut cmd = std::process::Command::new("git");
    cmd.args(["diff", "--stat"]).current_dir(working_dir);
    atomcode_capabilities::process_utils::suppress_console_window_sync(&mut cmd);
    let out = cmd.output()?;
    let stat = if out.status.success() {
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    } else {
        String::from_utf8_lossy(&out.stderr).trim_end().to_string()
    };
    Ok(CommandResult::Diff { stat })
}

fn render_context_file_status_block(working_dir: &std::path::Path) -> String {
    use atomcode_config::config::instructions::{InstructionLevel, LayeredInstructions};
    use atomcode_config::i18n::{t, Msg};
    let instructions = LayeredInstructions::load(working_dir);
    let mut out = t(Msg::StatusInstructionFilesHeader).into_owned();
    for line in instructions.status_lines(working_dir) {
        let scope = t(match line.level {
            InstructionLevel::Global => Msg::StatusInstructionScopeGlobal,
            InstructionLevel::Project => Msg::StatusInstructionScopeProject,
            InstructionLevel::User => Msg::StatusInstructionScopeUser,
        });
        let path = line.path.display().to_string();
        if line.found {
            out.push_str(&t(Msg::StatusInstructionPresent {
                path: &path,
                label: line.level.label(),
                scope: &scope,
            }));
        } else {
            out.push_str(&t(Msg::StatusInstructionMissing {
                path: &path,
                label: line.level.label(),
                scope: &scope,
            }));
        }
    }
    out.push('\n');
    out.push_str(&t(Msg::StatusMemoryFilesHeader));
    for (scope_msg, store) in [
        (
            Msg::StatusMemoryScopeGlobal,
            atomcode_capabilities::memory::MemoryStore::global(
                atomcode_coding::config::product_dirs_from_env().user(),
            ),
        ),
        (
            Msg::StatusMemoryScopeProject,
            atomcode_capabilities::memory::MemoryStore::project(
                &atomcode_coding::config::product_dirs_from_env().project(working_dir),
            ),
        ),
        (
            Msg::StatusMemoryScopeLocal,
            atomcode_capabilities::memory::MemoryStore::local(
                &atomcode_coding::config::product_dirs_from_env().project(working_dir),
            ),
        ),
    ] {
        let scope = t(scope_msg);
        let path = store.path().display().to_string();
        if store.path().is_file() {
            out.push_str(&t(Msg::StatusMemoryPresent {
                path: &path,
                scope: &scope,
            }));
        } else {
            out.push_str(&t(Msg::StatusMemoryMissing {
                path: &path,
                scope: &scope,
            }));
        }
    }
    out
}

fn render_login_line(user: Option<&str>) -> String {
    use atomcode_config::i18n::{t, Msg};
    match user {
        Some(u) => t(Msg::StatusLoginLoggedIn { user: u }).into_owned(),
        None => t(Msg::StatusLoginNotSignedIn).into_owned(),
    }
}

fn format_login_identity(name: Option<&str>, username: &str) -> String {
    match name
        .map(str::trim)
        .filter(|n| !n.is_empty() && *n != username)
    {
        Some(n) => format!("{n}({username})"),
        None => username.to_string(),
    }
}

fn render_login_line_from_stored_auth() -> String {
    match atomcode_auth::get_stored_auth(atomcode_coding::config::product_dirs_from_env().user()) {
        Some(a) => {
            let identity = format_login_identity(a.user.name.as_deref(), &a.user.username);
            render_login_line(Some(&identity))
        }
        None => render_login_line(None),
    }
}

fn render_cp_auth_error(e: &anyhow::Error, fallback: impl FnOnce() -> String) -> String {
    use atomcode_codingplan::is_auth_expired;
    use atomcode_config::i18n::{t, Msg};
    if is_auth_expired(e) {
        t(Msg::StatusCpAuthExpired).into_owned()
    } else {
        fallback()
    }
}

fn render_codingplan_status_for_status_cmd() -> String {
    tokio::task::block_in_place(|| {
        use atomcode_codingplan::setup::format_duration_secs;
        use atomcode_codingplan::Client;
        use atomcode_config::i18n::{t, Msg};

        let client =
            match Client::from_stored_auth(atomcode_coding::config::product_dirs_from_env().user())
            {
                Ok(c) => c,
                Err(e) => {
                    return render_cp_auth_error(&e, || t(Msg::StatusCpNotSignedIn).into_owned())
                }
            };
        let status = match client.status_v2() {
            Ok(s) => s,
            Err(e) => {
                return render_cp_auth_error(&e, || {
                    t(Msg::StatusCpFetchFailed {
                        error: &format!("{:#}", e),
                    })
                    .into_owned()
                })
            }
        };
        let plan = match &status.codingplan_free {
            Some(p) => p,
            None => {
                return t(Msg::StatusCpNoActive).into_owned();
            }
        };

        let mut out = t(Msg::StatusCpLine {
            plan: &plan.plan_name,
            expires_at: &plan.expires_at,
            remaining_days: plan.remaining_days,
            total_days: plan.total_days,
        })
        .into_owned();
        if !status.rate_limit_windows.is_empty() {
            for w in status
                .rate_limit_windows
                .iter()
                .filter(|w| w.show_enable == 1)
            {
                out.push_str(&t(Msg::StatusCpUsage {
                    usage: &w.display_desc(),
                    reset_at: &w.reset_at_display,
                    duration: &format_duration_secs(w.seconds_until_reset),
                }));
            }
        } else if status.window_quota_exhausted {
            if let Some(hint) = &status.window_quota_hint {
                out.push_str(&t(Msg::StatusCpWindowHint { hint }));
            } else {
                out.push_str(&t(Msg::StatusCpWindowExhausted));
            }
        } else if let Some(u) = &status.current_usage {
            out.push_str(&t(Msg::StatusCpUsage {
                usage: &u.display_desc(),
                reset_at: &u.reset_at_display,
                duration: &format_duration_secs(u.seconds_until_reset),
            }));
        }
        out
    })
}

fn assemble_status(
    login: &str,
    body: &str,
    codingplan: &str,
    proxy: &str,
    instructions: &str,
) -> String {
    let mut txt = String::with_capacity(
        login.len() + body.len() + codingplan.len() + proxy.len() + instructions.len() + 16,
    );
    txt.push_str(login);
    txt.push_str(body);
    txt.push_str(codingplan);
    txt.push_str(proxy);
    txt.push('\n');
    txt.push_str(instructions);
    txt
}

fn exec_status(
    working_dir: &std::path::Path,
    provider: Option<&str>,
) -> anyhow::Result<CommandResult> {
    use atomcode_config::i18n::{t, Msg};
    let config_path = atomcode_config::config::Config::default_path();
    let config = atomcode_config::config::Config::load(&config_path).ok();
    let provider_name = provider
        .map(|s| s.to_string())
        .or_else(|| config.as_ref().map(|c| c.default_provider.clone()))
        .unwrap_or_default();
    let model = config
        .as_ref()
        .and_then(|c| c.provider_config_for_selection(&provider_name))
        .map(|p| p.model)
        .unwrap_or_default();
    let auth =
        atomcode_auth::get_stored_auth(atomcode_coding::config::product_dirs_from_env().user());

    let body = t(Msg::StatusBody {
        model: &model,
        dir: &working_dir.display().to_string(),
        config: &config_path.display().to_string(),
    })
    .into_owned();
    let proxy_summary = config
        .as_ref()
        .map(|c| c.network.proxy.summary())
        .unwrap_or_else(|| "follow_system".to_string());
    let mut proxy_line = format!("  Proxy:  {}\n", proxy_summary);
    if let Some(mode) = config
        .as_ref()
        .map(|c| c.network.model_proxy.mode())
        .filter(|mode| *mode != atomcode_config::proxy::ModelProxyMode::Inherit)
    {
        proxy_line.push_str(
            &pt(PMsg::WebModelProxy {
                mode: &mode.as_str().to_string(),
            })
            .into_owned(),
        );
    }

    let text = assemble_status(
        &render_login_line_from_stored_auth(),
        &body,
        &render_codingplan_status_for_status_cmd(),
        &proxy_line,
        &render_context_file_status_block(working_dir),
    );

    Ok(CommandResult::Status {
        logged_in: auth.is_some(),
        username: auth.map(|a| a.user.username),
        provider: provider_name,
        model,
        working_dir: working_dir.display().to_string(),
        config_path: config_path.display().to_string(),
        text,
    })
}

fn exec_cost(
    working_dir: &std::path::Path,
    project_hash: Option<&str>,
    session_id: Option<&str>,
) -> anyhow::Result<CommandResult> {
    let sid = session_id.ok_or_else(|| anyhow::anyhow!(pt(PMsg::WebSessionIdRequiredCost)))?;
    let session = load_command_session_view(working_dir, project_hash, sid)?;
    let report = atomcode_capabilities::session::aggregate_session_cost(&session.meta);
    Ok(CommandResult::Cost {
        total_tokens: report.total_tokens as usize,
        turn_count: session.meta.turn_stats.len(),
        models: report
            .models
            .into_iter()
            .map(|model| CostModelResult {
                provider: model.provider_id,
                model: model.model_id,
                input_tokens: model.tokens.input,
                output_tokens: model.tokens.output,
                cached_tokens: model.tokens.cached_input,
            })
            .collect(),
        unattributed_tokens: report.unattributed_tokens,
    })
}

fn exec_todo(
    working_dir: &std::path::Path,
    project_hash: Option<&str>,
    session_id: Option<&str>,
) -> anyhow::Result<CommandResult> {
    let sid = session_id.ok_or_else(|| anyhow::anyhow!(pt(PMsg::WebSessionIdRequiredTodo)))?;
    let session = load_command_session_view(working_dir, project_hash, sid)?;

    Ok(CommandResult::Todo {
        items: todo_items_from_messages(&session.snapshot.messages),
    })
}

fn todo_items_from_messages(messages: &[atomcode_kernel::message::Message]) -> Vec<TodoItemJson> {
    // Fold the kernel-native call/result stream through the canonical projection. This shows
    // current successful state in `/todo`, matching the merged `todowrite` tool + the TUI.
    use atomcode_capabilities::tools::todo::{derive_current_todos, TodoStatus};
    let todos = derive_current_todos(messages);

    todos
        .into_iter()
        .map(|t| TodoItemJson {
            status: match t.status {
                TodoStatus::Pending => "pending",
                TodoStatus::InProgress => "in_progress",
                TodoStatus::Completed => "completed",
            }
            .to_string(),
            content: t.content,
        })
        .collect()
}

pub(crate) async fn run_command(
    State(state): State<AppState>,
    Json(req): Json<CommandReq>,
) -> impl IntoResponse {
    let working_dir = match req.working_dir.as_deref() {
        Some(d) if !d.is_empty() => std::path::PathBuf::from(d),
        _ => {
            return Json(CommandResult::Error {
                message: pt(PMsg::WebWorkingDirRequired).into(),
            })
        }
    };
    let result = match req.command.as_str() {
        "fork" => {
            exec_fork(
                &working_dir,
                req.project_hash.as_deref(),
                req.session_id.as_deref(),
                &req.arg,
            )
            .await
        }
        "quality" => match req.session_id {
            Some(session) => crate::native_live::quality(session, req.arg)
                .await
                .map(|text| CommandResult::Quality { text })
                .map_err(|error| {
                    anyhow::anyhow!(pt(PMsg::WebQualityCommandRequiresCurrentLiveSession {
                        error: &error.to_string()
                    }))
                }),
            None => Err(anyhow::anyhow!(pt(PMsg::WebSessionIdRequiredQuality))),
        },
        "undo" => exec_undo(
            &working_dir,
            req.session_id.as_deref(),
            &req.arg,
            req.project_hash.as_deref(),
        ),
        "remember" | "forget" | "memory" => {
            exec_memory_command(
                &working_dir,
                &req.command,
                &req.arg,
                atomcode_coding::config::product_dirs_from_env(),
            )
            .await
        }
        "context" => {
            exec_context(
                &working_dir,
                req.project_hash.as_deref(),
                req.session_id.as_deref(),
                req.provider.as_deref(),
            )
            .await
        }
        "compact" => {
            exec_compact(
                &working_dir,
                req.project_hash.as_deref(),
                req.session_id.as_deref(),
                req.provider.as_deref(),
                &req.arg,
                state.telemetry.clone(),
                &state.compactions,
            )
            .await
        }
        "whoami" => exec_whoami(),
        "config" => exec_config(),
        "diff" => exec_diff(&working_dir),
        "status" => exec_status(&working_dir, req.provider.as_deref()),
        "cost" => exec_cost(
            &working_dir,
            req.project_hash.as_deref(),
            req.session_id.as_deref(),
        ),
        "todo" => exec_todo(
            &working_dir,
            req.project_hash.as_deref(),
            req.session_id.as_deref(),
        ),
        other => Err(anyhow::anyhow!(pt(PMsg::WebUnknownCommand {
            value: &other.to_string()
        }))),
    };
    match result {
        Ok(r) => Json(r),
        Err(e) => Json(CommandResult::Error {
            message: e.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_capabilities::memory::MemoryStore;
    use atomcode_capabilities::session::PresentationFile;
    use atomcode_capabilities::session::{StorageOwner, TurnStat};

    #[test]
    fn a_running_compaction_is_stopped_by_its_own_session_only() {
        let compactions = RunningCompactions::default();
        assert!(!compactions.stop("s1"), "nothing runs yet");
        let running = compactions.start("s1");
        let other = compactions.start("s2");
        assert!(compactions.stop("s1"));
        assert!(running.stop.is_cancelled());
        assert!(!other.stop.is_cancelled());
        drop(running);
        assert!(!compactions.stop("s1"), "gone once it ended");
    }

    /// A session no runtime holds is summarized by `[compaction].summary_model` and
    /// billed to it, as a running one is — asked about what the person named. When
    /// that model does not answer, the conversation's does and the reply says so.
    #[tokio::test]
    async fn a_stored_session_is_summarized_by_the_configured_model() {
        let _home = crate::atomcode_home_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("ATOMCODE_HOME", value),
                    None => std::env::remove_var("ATOMCODE_HOME"),
                }
            }
        }
        let _restore = Restore(std::env::var_os("ATOMCODE_HOME"));
        std::env::set_var("ATOMCODE_HOME", home.path());

        // One gateway, two models; `refused-model` is not served.
        let asked = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let seen = asked.clone();
        let gateway = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move |Json(body): Json<serde_json::Value>| {
                let seen = seen.clone();
                async move {
                    let model = body["model"].as_str().unwrap_or_default().to_string();
                    seen.lock().unwrap().push(body);
                    if model == "refused-model" {
                        return axum::http::StatusCode::UNAUTHORIZED.into_response();
                    }
                    let chunk = serde_json::json!({
                        "id": "1", "object": "chat.completion.chunk", "model": model,
                        "choices": [{"index": 0, "finish_reason": "stop",
                            "delta": {"role": "assistant", "content": format!("## Goal\n- written by {model}")}}],
                        "usage": {"prompt_tokens": 100, "completion_tokens": 10, "total_tokens": 110},
                    });
                    (
                        [("content-type", "text/event-stream")],
                        format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                    )
                        .into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let serving = tokio::spawn(async move { axum::serve(listener, gateway).await });

        let manager = NativeSessionManager::for_project(
            project.path(),
            &atomcode_coding::config::product_dirs_from_env(),
        );
        let (telemetry, _) = atomcode_telemetry::Telemetry::in_memory("test".into());
        for (id, summary_model, writes) in [
            ("served", "cheap", "cheap-model"),
            ("replaced", "refused", "own-model"),
        ] {
            let provider = |name: &str| {
                format!(
                    "[providers.{name}]\ntype = \"openai\"\nbase_url = \"http://{address}/v1\"\n\
                     api_key = \"k\"\nmodel = \"{name}-model\"\ncontext_window = 128000\n"
                )
            };
            std::fs::write(
                home.path().join("config.toml"),
                format!(
                    "default_provider = \"own\"\n{}{}{}[compaction]\nsummary_model = \"{summary_model}\"\n",
                    provider("own"),
                    provider("cheap"),
                    provider("refused"),
                ),
            )
            .unwrap();
            let mut messages = Vec::new();
            for turn in 1..=3 {
                messages.push(atomcode_kernel::message::Message::user(format!(
                    "request {turn}"
                )));
                messages.push(atomcode_kernel::message::Message::assistant(
                    "answer ".repeat(12_000),
                    Vec::new(),
                ));
            }
            let mut meta = NativeSessionMeta::new(id, project.path().to_string_lossy(), 1);
            meta.owner = StorageOwner::Native;
            meta.message_count = messages.len() as u32;
            let lease = manager.acquire_lease(id).unwrap();
            manager
                .commit_native_import(
                    &lease,
                    Some(&atomcode_kernel::message::SessionSnapshot::new(messages)),
                    Some(&PresentationFile::default()),
                    &meta,
                )
                .unwrap();
            manager.open_as_events(&lease).unwrap();
            drop(lease);

            asked.lock().unwrap().clear();
            let result = exec_compact(
                project.path(),
                None,
                Some(id),
                Some("own"),
                "the parser",
                telemetry.clone(),
                &RunningCompactions::default(),
            )
            .await
            .unwrap();
            let CommandResult::Compact {
                applied,
                diagnostic,
                notice,
                ..
            } = result
            else {
                panic!("expected a compaction");
            };
            assert!(applied, "{id}: {diagnostic:?}");
            let stored = manager.load_native_session(id).unwrap();
            let written = format!("written by {writes}");
            assert!(
                stored
                    .snapshot
                    .messages
                    .iter()
                    .any(|message| message.text.contains(&written)),
                "{id}"
            );
            let billed: Vec<_> = stored
                .meta
                .detached_model_usage
                .iter()
                .map(|usage| usage.model_id.as_str())
                .collect();
            assert_eq!(billed, [writes], "{id}");
            let asked = asked.lock().unwrap();
            assert!(
                asked
                    .iter()
                    .all(|body| body.to_string().contains("the parser")),
                "{id}"
            );
            match summary_model {
                "cheap" => {
                    assert_eq!(notice, None);
                    assert!(asked.iter().all(|body| body["model"] == "cheap-model"));
                }
                _ => assert!(notice.unwrap().contains("refused")),
            }
        }
        serving.abort();
    }

    #[tokio::test]
    async fn standalone_fork_keeps_the_source_even_while_another_runtime_holds_it() {
        let _home = crate::atomcode_home_test_lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("ATOMCODE_HOME");
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => std::env::set_var("ATOMCODE_HOME", value),
                    None => std::env::remove_var("ATOMCODE_HOME"),
                }
            }
        }
        let _restore = Restore(previous);
        std::env::set_var("ATOMCODE_HOME", home.path());
        let manager = NativeSessionManager::for_project(
            project.path(),
            &atomcode_coding::config::product_dirs_from_env(),
        );
        let lease = manager.acquire_lease("source").unwrap();
        let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
            atomcode_kernel::message::Message::user("original context"),
        ]);
        let mut meta = NativeSessionMeta::new("source", project.path().to_string_lossy(), 1);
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
        manager.open_as_events(&lease).unwrap();
        let original = manager.load_events("source").unwrap();
        // Held by another runtime (a TUI in another terminal): copied from what
        // it committed, without taking the lease from it.
        let held = exec_fork(project.path(), None, Some("source"), "")
            .await
            .unwrap();
        let CommandResult::Fork {
            session_id: held_copy,
            ..
        } = held
        else {
            panic!("expected fork");
        };
        assert_eq!(manager.load_events(&held_copy).unwrap(), original);
        let copied_meta = manager.load_native_session(&held_copy).unwrap().meta;
        assert!(copied_meta.fork_info.is_none());
        assert!(copied_meta.name.ends_with(" (fork)"));
        // A later automatic fork must not collect the explicit copy, even
        // before the browser sends its first message or acquires a lease.
        let (_, _automatic) = manager
            .fork_native_session("source", "automatic", 50)
            .unwrap();
        assert_eq!(manager.load_events(&held_copy).unwrap(), original);
        assert!(
            manager.lease_is_held("source").unwrap(),
            "the holder keeps its session"
        );
        assert_eq!(manager.load_events("source").unwrap(), original);
        drop(lease);
        let result = exec_fork(project.path(), None, Some("source"), "")
            .await
            .unwrap();
        let CommandResult::Fork {
            session_id,
            source_id,
            ..
        } = result
        else {
            panic!("expected fork");
        };
        assert_eq!(source_id, "source");
        assert_ne!(session_id, source_id);
        assert_eq!(manager.load_events("source").unwrap(), original);
        assert_eq!(manager.load_events(&session_id).unwrap(), original);
        assert_eq!(manager.list().len(), 4);
        assert!(
            manager.acquire_lease(&session_id).is_ok(),
            "standalone copies have no live owner until opened"
        );
    }

    #[test]
    fn context_file_status_shows_instruction_and_memory_paths() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("AGENTS.md"), "project instructions").unwrap();
        let project_memory = MemoryStore::project(
            &atomcode_coding::config::product_dirs_from_env().project(project.path()),
        );
        std::fs::create_dir_all(project_memory.path().parent().unwrap()).unwrap();
        std::fs::write(project_memory.path(), "- remembered fact\n").unwrap();
        let status = render_context_file_status_block(project.path());
        assert!(status.contains(&project.path().join("AGENTS.md").display().to_string()));
        assert!(status.contains(&project_memory.path().display().to_string()));
        assert!(status.contains("(PROJECT)") || status.contains("（PROJECT）"));
    }

    /// Without a log, the last answer that carries a reading has the figure: one
    /// stopped halfway, or from a provider that reported nothing, does not.
    #[test]
    fn a_session_without_a_log_shows_its_last_reading() {
        use atomcode_kernel::message::{Message, MessageMeta};
        let answer = |used_tokens| {
            let mut answer = Message::assistant("ans", Vec::new());
            answer.meta = Some(MessageMeta {
                used_tokens,
                ..Default::default()
            });
            answer
        };
        assert_eq!(super::last_reading(&[Message::user("hi")]), 0);
        let half = Message::assistant("half", Vec::new());
        let messages = [Message::user("hi"), answer(40_000), answer(0), half];
        assert_eq!(super::last_reading(&messages), 40_000);
    }

    #[test]
    fn native_undo_preserves_updates_after_session_load() {
        use atomcode_capabilities::session::{
            DisplayAnchor, PresentationEntry, PresentationRole, TurnStat,
        };

        let dir = tempfile::tempdir().unwrap();
        let manager = NativeSessionManager::with_root(dir.path());
        let id = "native-undo";
        let snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
            atomcode_kernel::message::Message::user("first"),
            atomcode_kernel::message::Message::assistant("one", Vec::new()),
            atomcode_kernel::message::Message::user("second"),
            atomcode_kernel::message::Message::assistant("two", Vec::new()),
        ]);
        manager.save_snapshot(id, &snapshot).unwrap();
        let mut meta = NativeSessionMeta::new(id, "/p", 1);
        meta.owner = StorageOwner::Native;
        meta.message_count = 4;
        meta.turn_count = 3;
        meta.turn_stats = vec![
            TurnStat {
                after_message: 99,
                position_valid: false,
                turn_id: 99,
                round_count: 1,
                tool_call_count: 0,
                duration_ms: 1,
                total_tokens: 10,
                errored: false,
                used_tokens: 1,
                ctx_window: 10,
                model_usage: Vec::new(),
            },
            TurnStat {
                after_message: 2,
                position_valid: true,
                turn_id: 1,
                round_count: 1,
                tool_call_count: 0,
                duration_ms: 1,
                total_tokens: 1,
                errored: false,
                used_tokens: 1,
                ctx_window: 10,
                model_usage: Vec::new(),
            },
            TurnStat {
                after_message: 4,
                position_valid: true,
                turn_id: 2,
                round_count: 1,
                tool_call_count: 0,
                duration_ms: 1,
                total_tokens: 1,
                errored: false,
                used_tokens: 1,
                ctx_window: 10,
                model_usage: Vec::new(),
            },
        ];
        manager.write_meta(&meta).unwrap();
        let presentation = PresentationFile {
            v: atomcode_capabilities::session::presentation::PRESENTATION_VERSION,
            entries: vec![
                PresentationEntry {
                    anchor: DisplayAnchor::AfterTurn { turn_id: 1 },
                    role: PresentationRole::Assistant,
                    text: "keep".into(),
                },
                PresentationEntry {
                    anchor: DisplayAnchor::AfterTurn { turn_id: 2 },
                    role: PresentationRole::Assistant,
                    text: "drop".into(),
                },
            ],
        };
        manager.write_presentation(id, &presentation).unwrap();
        let lease = manager.acquire_lease(id).unwrap();
        manager.open_as_events(&lease).unwrap();
        let loaded = manager.load_native_session(id).unwrap();
        assert_eq!(loaded.snapshot.messages, snapshot.messages);

        manager.rename(id, "renamed after load").unwrap();
        manager
            .append_presentation(
                id,
                PresentationEntry {
                    anchor: DisplayAnchor::AfterTurn { turn_id: 1 },
                    role: PresentationRole::Assistant,
                    text: "late keep".into(),
                },
            )
            .unwrap();

        let result = exec_native_undo(
            NativeCommandSession {
                manager: NativeSessionManager::with_root(dir.path()),
                lease,
                loaded,
            },
            "",
        )
        .unwrap();

        assert!(matches!(result, CommandResult::Undo { undone: 1 }));
        let manager = NativeSessionManager::with_root(dir.path());
        assert_eq!(manager.load_snapshot(id).unwrap().messages.len(), 2);
        let meta = manager.read_meta(id).unwrap();
        assert_eq!(meta.turn_count, 2);
        assert!(!meta.turn_stats[0].position_valid);
        assert_eq!(meta.turn_stats[0].total_tokens, 10);
        assert_eq!(meta.name, "renamed after load");
        assert!(meta.user_renamed);
        let presentation = manager.read_presentation(id).unwrap();
        assert_eq!(presentation.entries.len(), 2);
        assert_eq!(presentation.entries[0].text, "keep");
        assert_eq!(presentation.entries[1].text, "late keep");
        assert!(presentation
            .entries
            .iter()
            .all(|entry| entry.text != "drop"));
    }

    #[test]
    fn native_compaction_preserves_updates_and_prunes_removed_turn_anchors() {
        use atomcode_capabilities::session::{
            DisplayAnchor, PresentationEntry, PresentationRole, TurnStat,
        };
        use atomcode_kernel::session::SessionEvent;

        let dir = tempfile::tempdir().unwrap();
        let manager = NativeSessionManager::with_root(dir.path());
        let id = "native-compact";
        let mut snapshot = atomcode_kernel::message::SessionSnapshot::new(vec![
            atomcode_kernel::message::Message::user("u1"),
            atomcode_kernel::message::Message::assistant("a1", Vec::new()),
            atomcode_kernel::message::Message::user("u2"),
            atomcode_kernel::message::Message::assistant("a2", Vec::new()),
            atomcode_kernel::message::Message::user("u3"),
            atomcode_kernel::message::Message::assistant("a3", Vec::new()),
        ]);
        snapshot.turn_counter = 8;
        manager.save_snapshot(id, &snapshot).unwrap();
        let stat = |after_message, turn_id| TurnStat {
            after_message,
            position_valid: true,
            turn_id,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 1,
            total_tokens: 1,
            errored: false,
            used_tokens: 1,
            ctx_window: 10,
            model_usage: Vec::new(),
        };
        let mut meta = NativeSessionMeta::new(id, "/p", 1);
        meta.owner = StorageOwner::Native;
        meta.message_count = 6;
        meta.turn_count = 3;
        meta.turn_stats = vec![stat(2, 1), stat(4, 2), stat(6, 3)];
        manager.write_meta(&meta).unwrap();
        let presentation = PresentationFile {
            v: atomcode_capabilities::session::presentation::PRESENTATION_VERSION,
            entries: vec![
                PresentationEntry {
                    anchor: DisplayAnchor::AfterTurn { turn_id: 1 },
                    role: PresentationRole::Assistant,
                    text: "removed".into(),
                },
                PresentationEntry {
                    anchor: DisplayAnchor::AfterTurn { turn_id: 2 },
                    role: PresentationRole::Assistant,
                    text: "summarised".into(),
                },
                PresentationEntry {
                    anchor: DisplayAnchor::AfterTurn { turn_id: 3 },
                    role: PresentationRole::Assistant,
                    text: "kept".into(),
                },
            ],
        };
        manager.write_presentation(id, &presentation).unwrap();
        let lease = manager.acquire_lease(id).unwrap();
        manager.open_as_events(&lease).unwrap();
        let loaded = manager.load_native_session(id).unwrap();
        assert_eq!(loaded.snapshot.messages, snapshot.messages);

        manager.rename(id, "renamed after load").unwrap();
        manager
            .append_presentation(
                id,
                PresentationEntry {
                    anchor: DisplayAnchor::AfterTurn { turn_id: 3 },
                    role: PresentationRole::Assistant,
                    text: "late kept".into(),
                },
            )
            .unwrap();

        // The first two turns are folded.
        let events = manager.load_events(id).unwrap();
        let last = events.last().map(|logged| logged.seq);
        let start = |wanted| {
            let found = events.iter().find(
                |logged| matches!(logged.event, SessionEvent::TurnStart { turn } if turn == wanted),
            );
            found.unwrap().seq
        };
        let facts = vec![SessionEvent::Compacted {
            turn: 3,
            from: 0,
            through: start(3) - 1,
            summary: "summary".into(),
        }];
        commit_native_compaction(
            NativeCommandSession {
                manager: NativeSessionManager::with_root(dir.path()),
                lease,
                loaded,
            },
            last,
            facts,
        )
        .unwrap();

        let manager = NativeSessionManager::with_root(dir.path());
        let snapshot = manager.load_snapshot(id).unwrap();
        assert_eq!(snapshot.messages.len(), 3);
        assert_eq!(snapshot.turn_counter, 8);
        let meta = manager.read_meta(id).unwrap();
        // The summarised turns' statistics are archived; the turn the summary
        // kept stays.
        assert_eq!(meta.turn_count, 1);
        assert_eq!(
            meta.turn_stats
                .iter()
                .map(|stat| stat.turn_id)
                .collect::<Vec<_>>(),
            vec![3]
        );
        assert_eq!(meta.detached_unattributed_tokens, 2);
        // A fact, not a rewrite: the log compacted through the kept turn.
        assert!(manager
            .load_events(id)
            .unwrap()
            .iter()
            .any(|logged| matches!(
                logged.event,
                atomcode_kernel::session::SessionEvent::Compacted { .. }
            )));
        assert_eq!(meta.name, "renamed after load");
        assert!(meta.user_renamed);
        let presentation = manager.read_presentation(id).unwrap();
        assert_eq!(presentation.entries.len(), 2);
        assert_eq!(presentation.entries[0].text, "kept");
        assert_eq!(presentation.entries[1].text, "late kept");
        assert!(presentation
            .entries
            .iter()
            .all(|entry| entry.text != "removed"));
    }

    #[tokio::test]
    async fn stateless_memory_uses_shared_flags_expiry_and_exact_mutations() {
        let dir = tempfile::tempdir().unwrap();
        let dirs =
            atomcode_capabilities::ProductDirs::new(dir.path().join("user"), ".test-product");
        let wd = dir.path().join("project");
        let store = MemoryStore::local(&dirs.project(&wd));
        let result = exec_memory_command(
            &wd,
            "remember",
            "--local --ttl-days 7 --topic runtime temporary fact",
            dirs.clone(),
        )
        .await
        .unwrap();
        assert!(matches!(result, CommandResult::Remember { scope, .. } if scope == "local"));
        let entry = store.entries().unwrap().remove(0);
        assert_eq!(entry.content, "temporary fact");
        assert_eq!(entry.metadata.topic.as_deref(), Some("runtime"));
        assert!(entry.metadata.expires_at.is_some());
        let query = exec_memory_command(&wd, "memory", "--local --expiring-within 7", dirs.clone())
            .await
            .unwrap();
        assert!(
            matches!(query, CommandResult::MemoryAction { text } if text.contains(&entry.metadata.id))
        );
        exec_memory_command(
            &wd,
            "forget",
            &format!("--local --id {}", entry.metadata.id),
            dirs.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            store.entries().unwrap()[0].metadata.status,
            atomcode_capabilities::memory::entry::MemoryStatus::Deprecated
        );
        exec_memory_command(
            &wd,
            "memory",
            &format!(
                "--local update {} --status active --clear-expiry",
                entry.metadata.id
            ),
            dirs.clone(),
        )
        .await
        .unwrap();
        assert!(store.entries().unwrap()[0].metadata.expires_at.is_none());
        let before = store.full_text().unwrap();
        assert!(
            exec_memory_command(&wd, "remember", "--ttl-days 0 invalid", dirs.clone())
                .await
                .is_err()
        );
        assert_eq!(store.full_text().unwrap(), before);
        let result = exec_memory_command(&wd, "memory", "", dirs.clone())
            .await
            .unwrap();
        assert!(
            matches!(result, CommandResult::Memory { text, local, .. } if text.contains(&entry.metadata.id) && local == vec!["temporary fact"])
        );
        let result = exec_memory_command(&wd, "forget", "temporary", dirs.clone())
            .await
            .unwrap();
        assert!(
            matches!(result, CommandResult::Forget { removed, text } if removed == vec!["temporary fact"] && text.contains("[local] temporary fact"))
        );
        assert!(store.entries().unwrap().is_empty());
    }

    #[test]
    fn cost_sums_turn_stats_tokens() {
        let mut meta = NativeSessionMeta::new("cost", "/tmp/cost-test", 1);
        meta.turn_stats.push(TurnStat {
            after_message: 2,
            position_valid: true,
            turn_id: 1,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 100,
            total_tokens: 100,
            errored: false,
            used_tokens: 0,
            ctx_window: 0,
            model_usage: Vec::new(),
        });
        meta.turn_stats.push(TurnStat {
            after_message: 4,
            position_valid: true,
            turn_id: 2,
            round_count: 1,
            tool_call_count: 0,
            duration_ms: 120,
            total_tokens: 250,
            errored: false,
            used_tokens: 0,
            ctx_window: 0,
            model_usage: Vec::new(),
        });
        let report = atomcode_capabilities::session::aggregate_session_cost(&meta);
        assert_eq!(report.total_tokens, 350);
        assert_eq!(report.unattributed_tokens, 350);
    }

    #[test]
    fn todo_derives_from_last_todowrite_call() {
        use atomcode_kernel::tool::ToolCall;

        let args = r#"{"todos":[{"content":"写测试","status":"in_progress"},{"content":"提交","status":"pending"}]}"#;
        let messages = vec![atomcode_kernel::message::Message::assistant(
            "",
            vec![ToolCall {
                id: "call1".into(),
                name: "todowrite".into(),
                arguments: args.into(),
            }],
        )];
        let todos = todo_items_from_messages(&messages);

        assert_eq!(todos.len(), 2);
        assert_eq!(todos[0].content, "写测试");
        assert_eq!(todos[1].content, "提交");
    }

    #[test]
    fn todo_ignores_failed_todowrite_call() {
        use atomcode_kernel::message::Message;
        use atomcode_kernel::tool::ToolCall;

        let messages = vec![
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "ok".into(),
                    name: "todowrite".into(),
                    arguments: r#"{"todos":[{"content":"保留任务","status":"in_progress"}]}"#
                        .into(),
                }],
            ),
            Message::tool_result("ok", "1 task", false),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "failed".into(),
                    name: "todowrite".into(),
                    arguments: r#"{"action":"add","content":"不应出现"}"#.into(),
                }],
            ),
            Message::tool_result("failed", "invalid todo", true),
        ];

        let todos = todo_items_from_messages(&messages);
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].content, "保留任务");
    }

    #[test]
    fn todo_empty_session_returns_empty() {
        let todos = todo_items_from_messages(&[]);
        assert!(todos.is_empty());
    }

    #[test]
    fn exec_diff_returns_stat_in_a_git_repo() {
        let dir = tempfile::tempdir().unwrap();
        // init a repo with one committed file + a working-tree change
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap()
        };
        run(&["init"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-m", "init"]);
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let res = exec_diff(dir.path()).unwrap();
        match res {
            CommandResult::Diff { stat } => assert!(stat.contains("a.txt"), "stat was: {stat}"),
            _ => panic!("wrong variant"),
        }
    }
}
