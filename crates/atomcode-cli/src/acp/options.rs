//! Session operating modes and config options: `session/set_mode` and
//! `session/set_config_option` handlers plus the mode/config catalog helpers.
//!
//! The ACP session surface exposes an execution mode (mapped to the kernel
//! [`RuntimeMode`]) and a config-option catalog (model / mode /
//! reasoning_effort selects). This module owns the wire → kernel mapping for
//! both, the shared catalog-apply logic, and the handlers that broadcast the
//! resulting `current_mode_update` / `config_option_update` notifications.

use agent_client_protocol::schema::v1::{
    ConfigOptionUpdate, CurrentModeUpdate, SessionConfigOption, SessionConfigOptionValue,
    SessionId, SessionMode, SessionModeState, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest,
    SetSessionModeResponse,
};
use agent_client_protocol::{Client, ConnectionTo, Error as AcpError};
use atomcode_coding::RuntimeMode;
use atomcode_config::i18n::{t, Msg};

use crate::acp::sessions::{SessionState, Sessions};
use atomcode_host_api::HostCommand;

// ── session modes / config option catalog helpers ────────────────────────────

/// The four kernel operating modes, advertised as ACP session modes.
pub fn session_modes() -> Vec<SessionMode> {
    [
        RuntimeMode::Build,
        RuntimeMode::AcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::Plan,
    ]
    .into_iter()
    .map(|mode| SessionMode::new(mode.wire(), mode.label()))
    .collect()
}

/// Map an ACP `SessionModeId` (the kernel wire name) back to [`RuntimeMode`].
pub fn runtime_mode_from_id(id: &str) -> Option<RuntimeMode> {
    match id {
        "build" => Some(RuntimeMode::Build),
        "accept_edits" => Some(RuntimeMode::AcceptEdits),
        "bypass" => Some(RuntimeMode::Auto),
        "plan" => Some(RuntimeMode::Plan),
        _ => None,
    }
}

/// Initial mode plus the full mode catalog; wire names stay unchanged.
pub fn session_mode_state(mode: RuntimeMode) -> SessionModeState {
    SessionModeState::new(mode.wire(), session_modes())
}

/// Apply a client-supplied value to one option in the catalog, in place.
///
/// A `select` option accepts a `ValueId`; a `boolean` option accepts a
/// `Boolean`. Returns `true` when the `config_id` was found and the value had
/// the right shape.
pub fn apply_config_option(
    catalog: &mut [SessionConfigOption],
    config_id: &str,
    value: &SessionConfigOptionValue,
) -> bool {
    for option in catalog.iter_mut() {
        if option.id.0.as_ref() != config_id {
            continue;
        }
        use agent_client_protocol::schema::v1::{SessionConfigKind, SessionConfigSelect};
        option.kind = match (&option.kind, value) {
            (SessionConfigKind::Select(select), SessionConfigOptionValue::ValueId { value }) => {
                SessionConfigKind::Select(SessionConfigSelect::new(
                    value.clone(),
                    select.options.clone(),
                ))
            }
            (SessionConfigKind::Boolean(_), SessionConfigOptionValue::Boolean { value }) => {
                SessionConfigKind::Boolean(
                    agent_client_protocol::schema::v1::SessionConfigBoolean::new(*value),
                )
            }
            _ => return false,
        };
        return true;
    }
    false
}

pub(super) fn set_config_selection(catalog: &mut [SessionConfigOption], id: &str, selection: &str) {
    apply_config_option(
        catalog,
        id,
        &SessionConfigOptionValue::value_id(selection.to_owned()),
    );
}

pub(super) fn record_mode(state: &mut SessionState, mode: RuntimeMode) -> bool {
    let changed = state.current_mode != mode;
    state.current_mode = mode;
    set_config_selection(&mut state.config_options, MODE_CONFIG_ID, mode.wire());
    changed
}

pub(super) fn mode_from_host(mode: atomcode_host_api::Mode) -> RuntimeMode {
    use atomcode_host_api::Mode;
    match mode {
        Mode::Plan => RuntimeMode::Plan,
        Mode::Ask => RuntimeMode::Build,
        Mode::AcceptEdits => RuntimeMode::AcceptEdits,
        Mode::Auto => RuntimeMode::Auto,
    }
}

// ── session/set_mode handler ─────────────────────────────────────────────────

/// Apply the command through the host. Live sessions publish its result
/// from the ordered host event stream. Test hosts without a reader use the reply.
async fn switch_runtime_mode(
    sessions: &Sessions,
    session_id: &SessionId,
    mode_id: &str,
) -> Result<(RuntimeMode, bool), AcpError> {
    let mode = runtime_mode_from_id(mode_id)
        .ok_or_else(|| AcpError::invalid_params().data(t(Msg::AcpUnknownMode { mode: mode_id })))?;
    let (control, session) = {
        let map = sessions.lock().await;
        match map.get(session_id.0.as_ref()) {
            Some(state) => (state.control.clone(), state.native_id.clone()),
            None => return Err(AcpError::invalid_params().data(t(Msg::AcpUnknownSession))),
        }
    };

    control
        .call(HostCommand::SetMode {
            session,
            mode: match mode {
                RuntimeMode::Plan => atomcode_host_api::Mode::Plan,
                // The contract names what a person chooses; the runtime names
                // what it does. `Ask` is this runtime's `Build`.
                RuntimeMode::Build => atomcode_host_api::Mode::Ask,
                RuntimeMode::AcceptEdits => atomcode_host_api::Mode::AcceptEdits,
                RuntimeMode::Auto => atomcode_host_api::Mode::Auto,
            },
        })
        .await
        .map_err(|e| {
            AcpError::internal_error().data(t(Msg::AcpSetModeFailed {
                error: &crate::tui_rewind::said(e),
            }))
        })?;

    let mut map = sessions.lock().await;
    let needs_notification = map
        .get_mut(session_id.0.as_ref())
        .filter(|state| state.turns.is_none())
        .is_some_and(|state| record_mode(state, mode));
    Ok((mode, needs_notification))
}

/// Switch the mode and broadcast `current_mode_update`.
///
/// Shared by `session/set_mode` and the `mode` session config option
/// (`handle_set_session_config_option`), so both entry points behave
/// identically. Unknown mode ids and unknown sessions are errors.
async fn apply_session_mode(
    sessions: &Sessions,
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
    mode_id: &str,
) -> Result<(), AcpError> {
    let (mode, needs_notification) = switch_runtime_mode(sessions, session_id, mode_id).await?;
    if needs_notification {
        let (_, catalog) =
            super::sessions::session_options(sessions, session_id.0.as_ref()).await?;
        notify_mode(cx, session_id, mode, &catalog)?;
    }
    Ok(())
}

pub(super) fn notify_mode(
    cx: &ConnectionTo<Client>,
    session_id: &SessionId,
    mode: RuntimeMode,
    catalog: &[SessionConfigOption],
) -> Result<(), AcpError> {
    cx.send_notification(SessionNotification::new(
        session_id.clone(),
        SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(mode.wire())),
    ))?;
    if !catalog.is_empty() {
        cx.send_notification(SessionNotification::new(
            session_id.clone(),
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(catalog.to_vec())),
        ))?;
    }
    Ok(())
}

/// Handle a `session/set_mode` request.
///
/// Maps the ACP mode id to the kernel [`RuntimeMode`], switches the live
/// runtime, and broadcasts `current_mode_update`. See [`apply_session_mode`].
pub async fn handle_set_session_mode(
    sessions: &Sessions,
    cx: &ConnectionTo<Client>,
    req: &SetSessionModeRequest,
) -> Result<SetSessionModeResponse, AcpError> {
    apply_session_mode(sessions, cx, &req.session_id, req.mode_id.0.as_ref()).await?;
    Ok(SetSessionModeResponse::new())
}

// ── session/set_config_option handler ────────────────────────────────────────

/// The config option id that drives kernel model reloads (a `select` over the
/// configured model catalog). Session config catalogs are built by the CLI
/// entry point; ACP matches on this stable id.
pub const MODEL_CONFIG_ID: &str = "model";

/// The config option id that switches the session's execution mode (a `select`
/// over the same mode ids as [`session_modes`]). Handled by delegating to
/// [`apply_session_mode`].
pub const MODE_CONFIG_ID: &str = "mode";

/// The config option id that sets the session's reasoning effort (a `select`
/// over [`REASONING_EFFORT_TIERS`], mirroring the TUI `/effort` command). Handled
/// by re-resolving the kernel config and reloading the provider.
pub const REASONING_EFFORT_CONFIG_ID: &str = "reasoning_effort";

/// Reasoning effort tiers accepted for [`REASONING_EFFORT_CONFIG_ID`], with the name
/// each is shown by: `off` (no opinion, API default), then every level the
/// configuration file may already name. Like qwen-code, only the value's legality is checked here — whether
/// the active provider/model honours it is the adapter's call (it may clamp or
/// ignore; the kernel `ReasoningEffort` doc says an adapter MAY ignore it).
pub const REASONING_EFFORT_TIERS: [(&str, Msg<'static>); 6] = [
    ("off", Msg::AcpEffortOff),
    ("low", Msg::AcpEffortLow),
    ("medium", Msg::AcpEffortMedium),
    ("high", Msg::AcpEffortHigh),
    ("xhigh", Msg::AcpEffortXhigh),
    ("max", Msg::AcpEffortMax),
];

/// Apply a `session/set_config_option` request to the session's catalog and
/// kernel state, without touching the wire (the caller sends the
/// notifications).
///
/// Returns the full updated catalog and, when the changed option was the
/// `mode` selector, the applied [`RuntimeMode`] so the caller can broadcast
/// `current_mode_update`. Failures leave the session state untouched.
pub(super) async fn apply_session_config_option(
    sessions: &Sessions,
    req: &SetSessionConfigOptionRequest,
) -> Result<(Vec<SessionConfigOption>, Option<RuntimeMode>), AcpError> {
    let (control, session, turns, mut catalog) = {
        let map = sessions.lock().await;
        match map.get(req.session_id.0.as_ref()) {
            Some(state) => (
                state.control.clone(),
                state.native_id.clone(),
                state.turns.clone(),
                state.config_options.clone(),
            ),
            None => return Err(AcpError::invalid_params().data(t(Msg::AcpUnknownSession))),
        }
    };
    if !apply_config_option(&mut catalog, req.config_id.0.as_ref(), &req.value) {
        return Err(AcpError::invalid_params().data(format!(
            "unknown session config option `{}` or value of the wrong shape",
            req.config_id.0
        )));
    }

    let mode_result = match req.config_id.0.as_ref() {
        // Execution mode: reuse the same validation path as `session/set_mode`
        // so both entry points stay consistent.
        MODE_CONFIG_ID => {
            let Some(value_id) = req.value.as_value_id() else {
                return Err(AcpError::invalid_params().data("`mode` option requires a value id"));
            };
            Some(switch_runtime_mode(sessions, &req.session_id, value_id.0.as_ref()).await?)
        }
        // Reasoning effort: only the value's legality is checked (qwen-code
        // semantics); whether the active provider honours it is the adapter's
        // choice. Re-resolve the kernel config so the effort lands on the wire.
        REASONING_EFFORT_CONFIG_ID => {
            let Some(value_id) = req.value.as_value_id() else {
                return Err(AcpError::invalid_params()
                    .data("`reasoning_effort` option requires a value id"));
            };
            let effort = value_id.0.as_ref();
            use atomcode_kernel::provider::ReasoningEffort;
            let level = match effort {
                "off" => None,
                "low" => Some(ReasoningEffort::Low),
                "medium" => Some(ReasoningEffort::Medium),
                "high" => Some(ReasoningEffort::High),
                "xhigh" => Some(ReasoningEffort::XHigh),
                "max" => Some(ReasoningEffort::Max),
                other => {
                    return Err(AcpError::invalid_params().data(t(Msg::AcpUnknownEffort {
                        effort: other,
                        choices: &REASONING_EFFORT_TIERS.map(|(tier, _)| tier).join(", "),
                    })))
                }
            };
            control
                .call(HostCommand::SetReasoningEffort {
                    session: session.clone(),
                    level,
                })
                .await
                .map_err(|e| {
                    AcpError::internal_error().data(t(Msg::AcpEffortFailed {
                        error: &crate::tui_rewind::said(e),
                    }))
                })?;
            None
        }
        // Model selector: reload the kernel provider from a freshly resolved
        // config so subsequent turns run on the selected model.
        MODEL_CONFIG_ID => {
            if let Some(value_id) = req.value.as_value_id() {
                // The name, not a configuration: resolving a model id is the
                // host's job (`HostConfig::for_model`), and this channel used to
                // do it here only because it had nowhere to send the name.
                control
                    .call(HostCommand::SwitchModel {
                        session: session.clone(),
                        model: value_id.0.as_ref().to_string(),
                    })
                    .await
                    .map_err(|e| {
                        AcpError::internal_error().data(t(Msg::AcpModelFailed {
                            error: &crate::tui_rewind::said(e),
                        }))
                    })?;
            } else {
                return Err(AcpError::invalid_params().data("model option requires a value id"));
            }
            None
        }
        _ => None,
    };

    // The request can finish before the corresponding ModeChanged event is
    // delivered. Reflect what the owner accepted in this response without
    // writing a competing mode into the live session projection.
    let mode = if let Some((mode, _)) = mode_result {
        Some(mode)
    } else if let Some(turns) = turns {
        Some(turns.runtime_mode().await?)
    } else {
        None
    };
    let mut map = sessions.lock().await;
    let state = map
        .get_mut(req.session_id.0.as_ref())
        .ok_or_else(|| AcpError::invalid_params().data(t(Msg::AcpUnknownSession)))?;
    if mode_result.is_none() {
        apply_config_option(
            &mut state.config_options,
            req.config_id.0.as_ref(),
            &req.value,
        );
    }
    let mut catalog = state.config_options.clone();
    if let Some(mode) = mode {
        set_config_selection(&mut catalog, MODE_CONFIG_ID, mode.wire());
    }
    let notify = mode_result.and_then(|(mode, notify)| notify.then_some(mode));
    Ok((catalog, notify))
}

/// Handle a `session/set_config_option` request.
///
/// Applies the option via [`apply_session_config_option`], broadcasts
/// `current_mode_update` when the mode changed and `config_option_update` with
/// the full updated catalog, then returns the catalog.
pub async fn handle_set_session_config_option(
    sessions: &Sessions,
    cx: &ConnectionTo<Client>,
    req: &SetSessionConfigOptionRequest,
) -> Result<SetSessionConfigOptionResponse, AcpError> {
    let (catalog, switched_mode) = apply_session_config_option(sessions, req).await?;
    if let Some(mode) = switched_mode {
        notify_mode(cx, &req.session_id, mode, &catalog)?;
    } else if req.config_id.0.as_ref() != MODE_CONFIG_ID {
        cx.send_notification(SessionNotification::new(
            req.session_id.clone(),
            SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(catalog.clone())),
        ))?;
    }
    Ok(SetSessionConfigOptionResponse::new(catalog))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::v1::{
        SessionConfigOption as Opt, SessionConfigOptionValue, SessionId,
        SetSessionConfigOptionRequest, SetSessionModeRequest,
    };
    use agent_client_protocol::{Agent, Channel, ConnectionTo, Responder};
    use std::sync::Arc;

    use crate::acp::sessions::test_support::sessions_with;
    use crate::acp::sessions::SessionState;

    #[test]
    fn mode_id_mapping_round_trips_kernel_wire_names() {
        use atomcode_coding::RuntimeMode as K;
        assert_eq!(runtime_mode_from_id("build"), Some(K::Build));
        assert_eq!(runtime_mode_from_id("accept_edits"), Some(K::AcceptEdits));
        assert_eq!(runtime_mode_from_id("bypass"), Some(K::Auto));
        assert_eq!(runtime_mode_from_id("plan"), Some(K::Plan));
        assert_eq!(runtime_mode_from_id("nope"), None);
        // The advertised mode ids are the kernel wire names.
        let modes = session_modes();
        let ids: Vec<&str> = modes.iter().map(|m| m.id.0.as_ref()).collect();
        assert_eq!(ids, vec!["build", "accept_edits", "bypass", "plan"]);
        let state = session_mode_state(RuntimeMode::Build);
        assert_eq!(state.current_mode_id.0.as_ref(), "build");
        assert_eq!(state.available_modes.len(), 4);
        for mode in [K::Plan, K::AcceptEdits, K::Auto] {
            assert_eq!(
                session_mode_state(mode).current_mode_id.0.as_ref(),
                mode.wire()
            );
        }
    }

    #[test]
    fn apply_config_option_updates_select_and_boolean() {
        use agent_client_protocol::schema::v1::{SessionConfigKind, SessionConfigValueId};
        let mut catalog = vec![
            Opt::select(
                "model",
                "Model",
                "m1",
                vec![
                    agent_client_protocol::schema::v1::SessionConfigSelectOption::new(
                        SessionConfigValueId::new("m1"),
                        "Model 1",
                    ),
                    agent_client_protocol::schema::v1::SessionConfigSelectOption::new(
                        SessionConfigValueId::new("m2"),
                        "Model 2",
                    ),
                ],
            ),
            Opt::boolean("verbose", "Verbose", false),
        ];

        assert!(apply_config_option(
            &mut catalog,
            "model",
            &SessionConfigOptionValue::value_id("m2")
        ));
        let SessionConfigKind::Select(select) = &catalog[0].kind else {
            panic!("model option must stay a select");
        };
        assert_eq!(select.current_value.0.as_ref(), "m2");

        assert!(apply_config_option(
            &mut catalog,
            "verbose",
            &SessionConfigOptionValue::boolean(true)
        ));
        let SessionConfigKind::Boolean(boolean) = &catalog[1].kind else {
            panic!("verbose option must stay a boolean");
        };
        assert!(boolean.current_value);

        // Unknown id and wrong-shape values are rejected.
        assert!(!apply_config_option(
            &mut catalog,
            "missing",
            &SessionConfigOptionValue::value_id("m1")
        ));
        assert!(!apply_config_option(
            &mut catalog,
            "model",
            &SessionConfigOptionValue::boolean(true)
        ));
    }

    #[tokio::test]
    async fn set_mode_switches_runtime_and_broadcasts() {
        use agent_client_protocol::schema::v1::SessionNotification;
        let (_ev_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let host = std::sync::Arc::new(crate::acp::sessions::RecordingHost::default());
        let state = SessionState {
            commands,
            control: host.clone(),
            events: std::sync::Arc::new(tokio::sync::Mutex::new(events)),
            front_end: atomcode_coding::front_end::FrontEnd::new(),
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
        let sessions: crate::acp::sessions::Sessions =
            std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
        sessions.lock().await.insert("acp-1".into(), state);

        // Minimal agent side: the exact handler under test, wired over an
        // in-memory channel. The client side sends the request and captures the
        // `current_mode_update` notification the handler broadcasts.
        let (agent_endpoint, client_endpoint) = Channel::duplex();
        let agent_sessions = Arc::clone(&sessions);
        let server = Agent
            .builder()
            .on_receive_request(
                async move |req: SetSessionModeRequest,
                            responder: Responder<SetSessionModeResponse>,
                            cx| {
                    match handle_set_session_mode(&agent_sessions, &cx, &req).await {
                        Ok(resp) => responder.respond(resp),
                        Err(err) => responder.respond_with_error(err),
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_endpoint);
        let server_task = tokio::spawn(server);

        let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let updates_for_handler = Arc::clone(&updates);
        Client
            .builder()
            .on_receive_notification(
                move |notif: SessionNotification, _cx| {
                    let updates = Arc::clone(&updates_for_handler);
                    async move {
                        updates
                            .lock()
                            .unwrap()
                            .push(serde_json::to_value(&notif.update).unwrap());
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(client_endpoint, |cx: ConnectionTo<Agent>| async move {
                let req = SetSessionModeRequest::new(SessionId::new("acp-1"), "plan");
                cx.send_request(req).block_task().await?;
                Ok(())
            })
            .await
            .unwrap();

        assert!(
            matches!(
                host.asked.lock().unwrap().first(),
                Some(atomcode_host_api::HostCommand::SetMode { .. })
            ),
            "the mode switch reaches the host"
        );
        server_task.abort();

        assert_eq!(
            sessions.lock().await.get("acp-1").unwrap().current_mode,
            RuntimeMode::Plan
        );
        let got = updates.lock().unwrap().clone();
        let mode_update = got
            .iter()
            .find(|u| u["sessionUpdate"] == "current_mode_update")
            .unwrap_or_else(|| panic!("no current_mode_update in updates: {got:?}"));
        assert_eq!(mode_update["currentModeId"], "plan");
    }

    /// The protocol allows `session/set_mode` and `session/set_config_option`
    /// at any time, including while a prompt turn is generating. Switches
    /// must complete while the session event reader owns the receiver.
    #[tokio::test]
    async fn mode_and_config_switches_complete_while_a_turn_is_running() {
        let (_ev_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let host = std::sync::Arc::new(crate::acp::sessions::RecordingHost::default());
        let state = SessionState {
            commands,
            control: host.clone(),
            events: std::sync::Arc::new(tokio::sync::Mutex::new(events)),
            front_end: atomcode_coding::front_end::FrontEnd::new(),
            turns: None,
            native_id: "test-native".to_string(),
            cwd: std::path::PathBuf::from("/work"),
            current_mode: RuntimeMode::Build,
            config_options: test_catalog(),
            usage: (0, 0),
            todos: Vec::new(),
            title: None,
            additional_directories: Vec::new(),
            catalog: std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new())),
        };
        let sessions: crate::acp::sessions::Sessions =
            Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::from([
                ("acp-1".to_string(), state),
            ])));

        // Hold the receiver as the session event reader does during a turn.
        let events_guard = Arc::clone(&sessions.lock().await.get("acp-1").unwrap().events);
        let _held = events_guard.lock().await;

        // 1. `session/set_mode` during the turn.
        switch_runtime_mode(&sessions, &SessionId::new("acp-1"), "plan")
            .await
            .expect("mode switch completes while a turn is running");

        // 2. `session/set_config_option` (reasoning_effort → provider reload) during the turn.
        let req = SetSessionConfigOptionRequest::new(
            SessionId::new("acp-1"),
            REASONING_EFFORT_CONFIG_ID,
            SessionConfigOptionValue::value_id("high"),
        );
        let (_catalog, switched_mode) = apply_session_config_option(&sessions, &req)
            .await
            .expect("config switch completes while a turn is running");
        assert!(switched_mode.is_none());

        drop(_held);
        // Both switches reached the host in order without waiting for the
        // session's event reader.
        let asked = host.asked.lock().unwrap();
        assert!(
            matches!(
                asked.first(),
                Some(atomcode_host_api::HostCommand::SetMode { .. })
            ),
            "{asked:?}"
        );
        assert!(
            matches!(
                asked.get(1),
                Some(atomcode_host_api::HostCommand::SetReasoningEffort { .. })
            ),
            "{asked:?}"
        );
        drop(asked);

        // Both switches committed to the session state.
        let map = sessions.lock().await;
        let state = map.get("acp-1").unwrap();
        assert_eq!(state.current_mode, RuntimeMode::Plan);
        assert!(state.config_options.iter().any(|o| {
            o.id.0.as_ref() == REASONING_EFFORT_CONFIG_ID
                && matches!(
                    &o.kind,
                    agent_client_protocol::schema::v1::SessionConfigKind::Select(s)
                        if s.current_value.0.as_ref() == "high"
                )
        }));
    }

    /// Live-session catalog with a `mode` select and a `reasoning_effort`
    /// select, mirroring what the CLI entry point builds.
    fn test_catalog() -> Vec<SessionConfigOption> {
        use agent_client_protocol::schema::v1::{
            SessionConfigOptionCategory, SessionConfigSelectOption,
        };
        vec![
            Opt::select(
                MODE_CONFIG_ID,
                "Mode",
                "build",
                [
                    ("build", "Build"),
                    ("accept_edits", "AcceptEdits"),
                    ("bypass", "Auto"),
                    ("plan", "Plan"),
                ]
                .into_iter()
                .map(|(value, name)| {
                    SessionConfigSelectOption::new(value.to_string(), name.to_string())
                })
                .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::Mode),
            Opt::select(
                REASONING_EFFORT_CONFIG_ID,
                "Reasoning effort",
                "off",
                [
                    ("off", Msg::AcpEffortOff),
                    ("high", Msg::AcpEffortHigh),
                    ("max", Msg::AcpEffortMax),
                ]
                .into_iter()
                .map(|(value, name)| SessionConfigSelectOption::new(value.to_string(), t(name)))
                .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        ]
    }

    /// Sessions seeded with [`test_catalog`] (no live control receiver — only
    /// for paths that reject before touching the kernel).
    fn sessions_with_catalog(entries: Vec<(&str, &str)>) -> crate::acp::sessions::Sessions {
        let map: std::collections::HashMap<String, SessionState> = entries
            .into_iter()
            .map(|(id, cwd)| {
                let (_ev_tx, events) = tokio::sync::mpsc::unbounded_channel();
                let (commands, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
                (
                    id.to_string(),
                    SessionState {
                        commands,
                        control: std::sync::Arc::new(crate::acp::sessions::SilentHost),
                        events: std::sync::Arc::new(tokio::sync::Mutex::new(events)),
                        front_end: atomcode_coding::front_end::FrontEnd::new(),
                        turns: None,
                        native_id: id.strip_prefix("acp-").unwrap_or(id).to_string(),
                        cwd: std::path::PathBuf::from(cwd),
                        current_mode: RuntimeMode::Build,
                        config_options: test_catalog(),
                        usage: (0, 0),
                        todos: Vec::new(),
                        title: None,
                        additional_directories: Vec::new(),
                        catalog: std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new())),
                    },
                )
            })
            .collect();
        std::sync::Arc::new(tokio::sync::Mutex::new(map))
    }

    /// Drive one rejected `set_config_option` request through the wired handler
    /// over an in-memory channel; returns the JSON-RPC error.
    async fn drive_set_config_option(
        sessions: crate::acp::sessions::Sessions,
        build_req: impl Fn() -> SetSessionConfigOptionRequest,
    ) -> agent_client_protocol::schema::v1::Error {
        let (agent_endpoint, client_endpoint) = Channel::duplex();
        let agent_sessions = Arc::clone(&sessions);
        let server = Agent
            .builder()
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            cx| {
                    match handle_set_session_config_option(&agent_sessions, &cx, &req).await {
                        Ok(resp) => responder.respond(resp),
                        Err(err) => responder.respond_with_error(err),
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_endpoint);
        let server_task = tokio::spawn(server);
        let result = Client
            .builder()
            .connect_with(client_endpoint, move |cx: ConnectionTo<Agent>| async move {
                let err = cx
                    .send_request(build_req())
                    .block_task()
                    .await
                    .expect_err("set_config_option must be rejected");
                Ok(err)
            })
            .await
            .unwrap();
        server_task.abort();
        result
    }

    #[tokio::test]
    async fn set_config_option_unknown_option_or_session_errors_via_agent() {
        let sessions = sessions_with(vec![("acp-1", "/work")]);

        let unknown_option = drive_set_config_option(Arc::clone(&sessions), || {
            SetSessionConfigOptionRequest::new(
                SessionId::new("acp-1"),
                "nope",
                SessionConfigOptionValue::value_id("x"),
            )
        })
        .await;
        assert!(
            error_data_says_unknown(&unknown_option),
            "{unknown_option:?}"
        );

        let unknown_session = drive_set_config_option(Arc::clone(&sessions), || {
            SetSessionConfigOptionRequest::new(
                SessionId::new("acp-missing"),
                "model",
                SessionConfigOptionValue::value_id("x"),
            )
        })
        .await;
        assert!(
            error_data_says_unknown(&unknown_session),
            "{unknown_session:?}"
        );
    }

    #[tokio::test]
    async fn set_config_option_mode_switches_runtime_and_broadcasts() {
        use agent_client_protocol::schema::v1::SessionNotification;
        let (_ev_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let host = std::sync::Arc::new(crate::acp::sessions::RecordingHost::default());
        let state = SessionState {
            commands,
            control: host.clone(),
            events: std::sync::Arc::new(tokio::sync::Mutex::new(events)),
            front_end: atomcode_coding::front_end::FrontEnd::new(),
            turns: None,
            native_id: "test-native".to_string(),
            cwd: std::path::PathBuf::from("/work"),
            current_mode: RuntimeMode::Build,
            config_options: test_catalog(),
            usage: (0, 0),
            todos: Vec::new(),
            title: None,
            additional_directories: Vec::new(),
            catalog: std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new())),
        };
        let sessions: crate::acp::sessions::Sessions =
            Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::from([
                ("acp-1".to_string(), state),
            ])));

        let (agent_endpoint, client_endpoint) = Channel::duplex();
        let agent_sessions = Arc::clone(&sessions);
        let server = Agent
            .builder()
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            cx| {
                    match handle_set_session_config_option(&agent_sessions, &cx, &req).await {
                        Ok(resp) => responder.respond(resp),
                        Err(err) => responder.respond_with_error(err),
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_endpoint);
        let server_task = tokio::spawn(server);

        let updates: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let updates_for_handler = Arc::clone(&updates);
        let resp: SetSessionConfigOptionResponse = Client
            .builder()
            .on_receive_notification(
                move |notif: SessionNotification, _cx| {
                    let updates = Arc::clone(&updates_for_handler);
                    async move {
                        updates
                            .lock()
                            .unwrap()
                            .push(serde_json::to_value(&notif.update).unwrap());
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(client_endpoint, |cx: ConnectionTo<Agent>| async move {
                let resp: SetSessionConfigOptionResponse = cx
                    .send_request(SetSessionConfigOptionRequest::new(
                        SessionId::new("acp-1"),
                        MODE_CONFIG_ID,
                        SessionConfigOptionValue::value_id("plan"),
                    ))
                    .block_task()
                    .await?;
                Ok(resp)
            })
            .await
            .unwrap();
        assert!(
            matches!(
                host.asked.lock().unwrap().first(),
                Some(atomcode_host_api::HostCommand::SetMode { .. })
            ),
            "the mode switch reaches the host"
        );
        server_task.abort();

        assert_eq!(
            sessions.lock().await.get("acp-1").unwrap().current_mode,
            RuntimeMode::Plan
        );
        let got = updates.lock().unwrap().clone();
        assert!(
            got.iter().any(
                |u| u["sessionUpdate"] == "current_mode_update" && u["currentModeId"] == "plan"
            ),
            "current_mode_update must be broadcast for the mode switch: {got:?}"
        );
        let mode_option = resp
            .config_options
            .iter()
            .find(|o| o.id.0.as_ref() == MODE_CONFIG_ID)
            .unwrap();
        let json = serde_json::to_value(mode_option).unwrap();
        assert_eq!(json["currentValue"], "plan", "{json}");
    }

    #[tokio::test]
    async fn set_config_option_reasoning_effort_reaches_the_host() {
        // Nothing owns the runtime: the effort switch must not need it any
        // more — it is the host's, and that is the point of this criterion.
        let (_ev_tx, events) = tokio::sync::mpsc::unbounded_channel();
        let host = std::sync::Arc::new(crate::acp::sessions::RecordingHost::default());
        let (commands, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let state = SessionState {
            commands,
            control: host.clone(),
            events: std::sync::Arc::new(tokio::sync::Mutex::new(events)),
            front_end: atomcode_coding::front_end::FrontEnd::new(),
            turns: None,
            native_id: "test-native".to_string(),
            cwd: std::path::PathBuf::from("/work"),
            current_mode: RuntimeMode::Build,
            config_options: test_catalog(),
            usage: (0, 0),
            todos: Vec::new(),
            title: None,
            additional_directories: Vec::new(),
            catalog: std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new())),
        };
        let sessions: crate::acp::sessions::Sessions =
            Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::from([
                ("acp-1".to_string(), state),
            ])));

        let (agent_endpoint, client_endpoint) = Channel::duplex();
        let agent_sessions = Arc::clone(&sessions);
        let server = Agent
            .builder()
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            cx| {
                    match handle_set_session_config_option(&agent_sessions, &cx, &req).await {
                        Ok(resp) => responder.respond(resp),
                        Err(err) => responder.respond_with_error(err),
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_endpoint);
        let server_task = tokio::spawn(server);

        Client
            .builder()
            .connect_with(client_endpoint, |cx: ConnectionTo<Agent>| async move {
                cx.send_request(SetSessionConfigOptionRequest::new(
                    SessionId::new("acp-1"),
                    REASONING_EFFORT_CONFIG_ID,
                    SessionConfigOptionValue::value_id("max"),
                ))
                .block_task()
                .await
                .expect("a legal effort the host accepts goes through");
                Ok(())
            })
            .await
            .unwrap();
        server_task.abort();

        // What the wire asked for reached the host as the contract's own knob,
        // with the tier mapped: this channel offers `off | high | max`, and
        // `max` is `ReasoningEffort::Max`. It used to be a whole configuration
        // rebuilt here from a resolver closure; resolving is the host's job.
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![atomcode_host_api::HostCommand::SetReasoningEffort {
                session: "test-native".to_string(),
                level: Some(atomcode_kernel::provider::ReasoningEffort::Max),
            }]
        );
    }

    #[tokio::test]
    async fn set_config_option_rejects_invalid_mode_or_effort() {
        let sessions = sessions_with_catalog(vec![("acp-1", "/work")]);

        let bad_mode = drive_set_config_option(Arc::clone(&sessions), || {
            SetSessionConfigOptionRequest::new(
                SessionId::new("acp-1"),
                MODE_CONFIG_ID,
                SessionConfigOptionValue::value_id("turbo"),
            )
        })
        .await;
        assert!(
            err_data(&bad_mode).contains("不认识的会话模式"),
            "{bad_mode:?}"
        );

        let bad_effort = drive_set_config_option(Arc::clone(&sessions), || {
            SetSessionConfigOptionRequest::new(
                SessionId::new("acp-1"),
                REASONING_EFFORT_CONFIG_ID,
                SessionConfigOptionValue::value_id("ultra"),
            )
        })
        .await;
        assert!(
            err_data(&bad_effort).contains("不认识的思考强度"),
            "{bad_effort:?}"
        );
    }

    /// What the configuration file may say is what a client can be shown as chosen.
    #[test]
    fn every_level_the_configuration_names_can_be_chosen() {
        for level in atomcode_config::config::REASONING_EFFORT_LEVELS {
            assert!(REASONING_EFFORT_TIERS
                .iter()
                .any(|(tier, _)| *tier == level));
        }
    }

    fn err_data(err: &agent_client_protocol::schema::v1::Error) -> String {
        err.data
            .as_ref()
            .and_then(|data| data.as_str())
            .unwrap_or_default()
            .to_string()
    }

    fn error_data_says_unknown(err: &agent_client_protocol::schema::v1::Error) -> bool {
        err.data
            .as_ref()
            .and_then(|data| data.as_str())
            .map(|text| text.contains("unknown") || text.contains("没有这个会话"))
            .unwrap_or(false)
    }
}
