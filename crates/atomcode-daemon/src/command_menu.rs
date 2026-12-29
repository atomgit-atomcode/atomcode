//! Temporary owner for slash commands opened on an idle, independent WebUI session.
use super::{ActiveChatRegistry, AppState, ChatOwner};
use atomcode_coding::{CodingRuntimeEvent, CodingRuntimeHandle, RuntimeGeneration};
use atomcode_config::i18n::{t, Msg};
use axum::{
    extract::State,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
pub(crate) struct OpenMenu {
    approval_mode: Option<super::approval_mode::ApprovalMode>,
    session_id: String,
}

#[derive(Deserialize)]
pub(crate) struct MenuIdentity {
    session_id: String,
    menu_id: String,
}

type EventSender = tokio::sync::mpsc::UnboundedSender<serde_json::Value>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Approval,
    Question,
}

pub(crate) struct Interaction {
    events: EventSender,
    pending: std::collections::HashMap<uuid::Uuid, (u64, u64, RequestKind)>,
}

impl Interaction {
    pub(crate) fn new(events: EventSender) -> Self {
        Self {
            events,
            pending: Default::default(),
        }
    }

    fn publish(
        &mut self,
        generation: u64,
        request: atomcode_coding::runtime::RuntimeRequest,
    ) -> bool {
        use atomcode_capabilities::tools::{
            request_user_input::REQUEST_USER_INPUT_KIND, ApprovalRequest, APPROVAL_KIND,
        };
        let token = uuid::Uuid::new_v4();
        let (kind, event) = match request.kind.as_str() {
            APPROVAL_KIND => {
                let Ok(approval) = serde_json::from_value::<ApprovalRequest>(request.payload)
                else {
                    return false;
                };
                (
                    RequestKind::Approval,
                    json!({"type":"approval","approval_id":token,"tool_name":approval.tool,"reason":approval.reason.unwrap_or_default(),"call_id":approval.call_id,"arguments":approval.args}),
                )
            }
            REQUEST_USER_INPUT_KIND => (
                RequestKind::Question,
                json!({"type":"question","approval_id":token,"request_id":request.id,"payload":request.payload}),
            ),
            _ => return false,
        };
        if self.events.send(event).is_err() {
            return false;
        }
        self.pending.insert(token, (generation, request.id, kind));
        true
    }

    fn resolve(&mut self, generation: u64, id: u64) {
        self.pending.retain(|key, value| {
            if (value.0, value.1) != (generation, id) {
                return true;
            }
            let _ = self
                .events
                .send(json!({"type":"resolved","approval_id":key}));
            false
        });
    }
}

#[derive(Deserialize)]
pub(crate) struct Answer {
    session_id: String,
    menu_id: String,
    approval_id: uuid::Uuid,
    #[serde(flatten)]
    reply: Reply,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Reply {
    Approval {
        allow: bool,
    },
    Question {
        question: super::live_api::UserInputAnswerReq,
    },
}

pub(crate) async fn answer(State(state): State<AppState>, Json(req): Json<Answer>) -> Response {
    let target = {
        let mut index = state.active_chats.inner.write().await;
        index.operations.get_mut(&req.menu_id).and_then(|op| {
            if op.session_id.as_deref() != Some(req.session_id.as_str())
                || op.cancellation.is_cancelled()
            {
                return None;
            }
            let handle = op.runtime.borrow().clone()?;
            let interaction = op.menu_interaction.as_mut()?;
            let &(generation, id, kind) = interaction.pending.get(&req.approval_id)?;
            match (&req.reply, kind) {
                (Reply::Approval { .. }, RequestKind::Approval) => (),
                (Reply::Question { question }, RequestKind::Question)
                    if question.request_id == id =>
                {
                    ()
                }
                _ => return None,
            }
            interaction.pending.remove(&req.approval_id);
            Some((handle, generation, id))
        })
    };
    let Some((handle, generation, id)) = target else {
        return super::live_api::plugin_command_error("approval expired");
    };
    let value = match req.reply {
        Reply::Approval { allow } => json!({"decision":if allow {"allow"} else {"deny"}}),
        Reply::Question { question } => question.into_response_value(),
    };
    match handle.respond_at_generation(generation, id, value).await {
        Ok(()) => Json(json!({"accepted":true})).into_response(),
        Err(error) => super::live_api::plugin_command_error(error),
    }
}

impl ActiveChatRegistry {
    pub(crate) async fn menu_command_target(
        &self,
        session: &str,
        id: &str,
    ) -> Option<(RuntimeGeneration, CodingRuntimeHandle)> {
        let index = self.inner.read().await;
        let op = index.operations.get(id)?;
        if op.owner != ChatOwner::Menu
            || op.session_id.as_deref() != Some(session)
            || op.cancellation.is_cancelled()
        {
            return None;
        }
        let handle = op.runtime.borrow().clone()?;
        Some((RuntimeGeneration(handle.status().generation), handle))
    }

    pub(crate) async fn claim_menu(
        &self,
        session: &str,
        id: &str,
        interaction: Option<Interaction>,
    ) -> Option<(RuntimeGeneration, CodingRuntimeHandle, CancellationToken)> {
        let mut index = self.inner.write().await;
        let op = index.operations.get_mut(id)?;
        if op.owner != ChatOwner::Menu
            || op.session_id.as_deref() != Some(session)
            || op.cancellation.is_cancelled()
        {
            return None;
        }
        let handle = op.runtime.borrow().clone()?;
        op.menu_interaction = interaction;
        op.owner = ChatOwner::Command;
        Some((
            RuntimeGeneration(handle.status().generation),
            handle,
            op.cancellation.clone(),
        ))
    }
}

pub(crate) async fn close(
    State(state): State<AppState>,
    Json(req): Json<MenuIdentity>,
) -> impl IntoResponse {
    let index = state.active_chats.inner.read().await;
    if let Some(op) = index.operations.get(&req.menu_id) {
        if op.owner != ChatOwner::Turn && op.session_id.as_deref() == Some(req.session_id.as_str())
        {
            op.cancellation.cancel();
        }
    }
    axum::http::StatusCode::NO_CONTENT
}

pub(crate) async fn open(State(state): State<AppState>, Json(req): Json<OpenMenu>) -> Response {
    match open_menu(state, req).await {
        Ok(value) => Json(value).into_response(),
        Err(error) => super::live_api::plugin_command_error(error),
    }
}

async fn open_menu(state: AppState, req: OpenMenu) -> anyhow::Result<serde_json::Value> {
    let session = req.session_id;
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let trusted = tokio::task::spawn_blocking(move || {
        atomcode_capabilities::plugin::dsh_trust::selected(&dirs)
    })
    .await??;
    if !trusted
        .into_iter()
        .any(|(_, decision)| matches!(decision, Ok(true)))
    {
        return Ok(json!({"menu_id":null,"commands":[]}));
    }
    let dir = state.project.read().await.working_dir.clone();
    let resolved = super::resolve_chat_session(&dir, Some(&session))?;
    anyhow::ensure!(
        resolved.session_id == session,
        t(Msg::WebExpectedCanonicalSessionId)
    );
    let config = atomcode_config::ConfigStore::default_store().read()?.config;
    let (provider, _) = super::resolve_chat_provider(&config, None)?;
    let mut cfg = super::live_api::chat_runtime_config(
        &config,
        &provider,
        &resolved.effective_working_dir,
        state.telemetry.clone(),
    );
    cfg.initial_mode = super::effective_chat_approval_mode(req.approval_mode);
    let registry = state.active_chats;
    let admission = registry
        .reserve(Some(&session), None, ChatOwner::Menu)
        .await
        .map_err(|_| anyhow::anyhow!(t(Msg::WebSessionBusy)))?;
    let id = admission.operation_id;
    let cancel = admission.cancellation;
    let abandoned = cancel.clone().drop_guard();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let owner_id = id.clone();
    let cleanup = registry.clone();
    let owner = tokio::spawn(serve_menu(cfg, registry, owner_id, session, cancel, tx));
    let cleanup_id = id.clone();
    tokio::spawn(async move {
        let _ = owner.await;
        cleanup.complete(&cleanup_id).await;
    });
    let commands = rx.await??;
    abandoned.disarm();
    Ok(json!({"menu_id":id,"commands":commands}))
}

async fn serve_menu(
    cfg: atomcode_coding::CodingRuntimeConfig,
    registry: ActiveChatRegistry,
    owner_id: String,
    session: String,
    cancel: CancellationToken,
    tx: tokio::sync::oneshot::Sender<
        anyhow::Result<Vec<atomcode_coding::runtime::PluginCommandListing>>,
    >,
) {
    let runtime = super::start_native_runtime_with_session(
        cfg,
        atomcode_coding::SessionMode::Resume(session.clone()),
    )
    .await;
    let (mut runtime, _) = match runtime {
        Ok(value) => value,
        Err(error) => {
            let _ = tx.send(Err(anyhow::anyhow!(error)));
            return;
        }
    };
    let handle = &runtime.handle;
    registry
        .bind_runtime(&owner_id, &session, handle.clone())
        .await;
    let generation = RuntimeGeneration(handle.status().generation);
    // Shadow attachment publishes scoped commands after native mount returns.
    // Bound discovery even for a trusted package that only contributes tools.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let result = loop {
        let result = handle.plugin_commands(session.clone(), generation).await;
        if !matches!(&result, Ok(items) if items.is_empty())
            || tokio::time::Instant::now() >= deadline
        {
            break result;
        }
        tokio::select! {
            _ = cancel.cancelled() => break result,
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    };
    let keep = result.as_ref().is_ok_and(|items| !items.is_empty());
    if tx.send(result.map_err(anyhow::Error::from)).is_ok() && keep {
        let expiry = tokio::time::sleep(Duration::from_secs(90));
        tokio::pin!(expiry);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = &mut expiry => break,
                event = runtime.events.recv() => {
                    let Some(event) = event else { break };
                    match event.event {
                        CodingRuntimeEvent::Request(request) => {
                            let id = request.id;
                            let published = {
                                let mut index = registry.inner.write().await;
                                index.operations.get_mut(&owner_id).and_then(|op| op.menu_interaction.as_mut())
                                    .is_some_and(|interaction| interaction.publish(event.generation, request))
                            };
                            if !published { let _ = handle.respond_at_generation(event.generation, id, serde_json::Value::Null).await; }
                        }
                        CodingRuntimeEvent::RequestResolved {id,..} => {
                            let mut index = registry.inner.write().await;
                            if let Some(interaction) = index.operations.get_mut(&owner_id).and_then(|op| op.menu_interaction.as_mut()) {
                                interaction.resolve(event.generation,id);
                            }
                        }
                        CodingRuntimeEvent::RuntimeStopped(_) => break,
                        _ => {}
                    }
                }
            }
        }
    }
    cancel.cancel();
    let _ = handle.shutdown().await;
    let _ = runtime.task.await;
}
