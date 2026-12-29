//! ACP slash commands: `available_commands_update` advertisement and local
//! execution.
//!
//! **The table lives here now** (2026-09-18, plan M6.3). It used to be the
//! `acp: true` subset of `atomcode_tuix::commands` — the last thing outside
//! `main.rs`'s deliberate `--classic` hatch that reached into the old front
//! end, and so the last thing standing between the plan and 6.4.
//!
//! Sourcing it there never bought what the old comment claimed. The handlers
//! were always ACP's own; what came across was 16 names and 16 sentences, and
//! a flag on a table belonging to a front end that ACP does not run. What is
//! advertised on this channel is this channel's business.
//!
//! **Interim, on purpose.** The end state in the plan is to project this from
//! the command catalog that travels with `AgentDescription`, which needs the
//! rest of 6.3 (this session holding a `HostConnection` rather than a
//! `CodingRuntimeHandle`). Until then the table is here, pinned by a criterion
//! against the set ACP advertised before the move, so the wire does not shift
//! under a client while the plumbing changes.
//!
//! Handlers never render TUI chrome; they return plain text that the turn loop
//! replies with before ending the turn (no model round-trip). Mode / effort /
//! model changes reuse the `session/set_config_option` path so slash state and
//! the config catalog can never diverge.

use agent_client_protocol::schema::v1::{
    AvailableCommand, AvailableCommandInput, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionValue, SessionId, SessionUpdate, SetSessionConfigOptionRequest,
    UnstructuredCommandInput,
};
use agent_client_protocol::{Client, ConnectionTo};
use atomcode_capabilities::tools::todo::{TodoItem, TodoStatus};
use atomcode_coding::RuntimeMode;
use atomcode_config::i18n::{t, Msg};
use atomcode_host_api::{HostCommand, HostReply};
use atomcode_kernel::event::AgentCommand;

use crate::acp::options::{
    handle_set_session_config_option, MODEL_CONFIG_ID, MODE_CONFIG_ID, REASONING_EFFORT_CONFIG_ID,
};
use crate::acp::sessions::Sessions;

/// One command this channel advertises and runs itself.
#[derive(Clone, Copy, Debug)]
pub struct AcpCommand {
    pub name: &'static str,
    pub desc: Msg<'static>,
}

/// What the ACP channel offers. Identical to the set that used to come from
/// the old front end's table, name for name and word for word — see
/// `the_advertised_commands_are_the_ones_acp_can_actually_run`.
const ACP_COMMANDS: &[AcpCommand] = &[
    AcpCommand {
        name: "model",
        desc: Msg::AcpAboutModel,
    },
    AcpCommand {
        name: "status",
        desc: Msg::AcpAboutStatus,
    },
    AcpCommand {
        name: "config",
        desc: Msg::AcpAboutConfig,
    },
    AcpCommand {
        name: "diff",
        desc: Msg::AcpAboutDiff,
    },
    AcpCommand {
        name: "usage",
        desc: Msg::AcpAboutUsage,
    },
    AcpCommand {
        name: "cost",
        desc: Msg::AcpAboutCost,
    },
    AcpCommand {
        name: "context",
        desc: Msg::AcpAboutContext,
    },
    AcpCommand {
        name: "compact",
        desc: Msg::AcpAboutCompact,
    },
    AcpCommand {
        name: "undo",
        desc: Msg::AcpAboutUndo,
    },
    AcpCommand {
        name: "plan",
        desc: Msg::AcpAboutPlan,
    },
    AcpCommand {
        name: "build",
        desc: Msg::AcpAboutBuild,
    },
    AcpCommand {
        name: "auto",
        desc: Msg::AcpAboutAuto,
    },
    AcpCommand {
        name: "effort",
        desc: Msg::AcpAboutEffort,
    },
    AcpCommand {
        name: "help",
        desc: Msg::AcpAboutHelp,
    },
    AcpCommand {
        name: "todo",
        desc: Msg::AcpAboutTodo,
    },
];

/// The commands advertised on the ACP channel, mapped from the one command
/// table (`acp: true`, not hidden) and sorted by name.
/// One name, one sentence, and how its argument is written — what both wire
/// versions advertise, whoever it came from.
struct Advert {
    name: String,
    about: String,
    hint: Option<String>,
}

fn local_hint(name: &str) -> Option<String> {
    Some(match name {
        "undo" => t(Msg::AcpHintUndo).into_owned(),
        "effort" => "high | max | off".to_string(),
        "model" => t(Msg::AcpHintModel).into_owned(),
        _ => return None,
    })
}

/// Everything this session offers: the commands this channel runs itself, and
/// the ones the agent registered.
///
/// Two sources because there are two kinds, and neither can stand for the
/// other. `model`, `undo` and the rest are answered here against session state
/// the agent knows nothing about; `goal`, `review`, `worktree` and whatever a
/// row mounted are the agent's, and this channel only knows them because the
/// description says so. A name in both is the local one — that is what runs
/// when this channel sees it, so advertising the agent's sentence for it would
/// describe something the client will never get.
fn adverts(catalog: &[atomcode_kernel::agent::CommandDescription]) -> Vec<Advert> {
    let mut out: Vec<Advert> = ACP_COMMANDS
        .iter()
        .map(|c| Advert {
            name: c.name.to_string(),
            about: t(c.desc).into_owned(),
            hint: local_hint(c.name),
        })
        .collect();
    for command in catalog {
        if out.iter().any(|a| a.name == command.name) {
            continue;
        }
        out.push(Advert {
            name: command.name.clone(),
            about: command.summary.clone(),
            hint: command.usage.clone(),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// What `sid`'s agent offers right now, or nothing when there is no such
/// session (which the caller is about to find out anyway).
pub async fn catalog_of(
    sessions: &Sessions,
    sid: &str,
) -> Vec<atomcode_kernel::agent::CommandDescription> {
    let held = {
        let map = sessions.lock().await;
        match map.get(sid) {
            Some(state) => state.catalog.clone(),
            None => return Vec::new(),
        }
    };
    let catalog = held.lock().await;
    catalog.clone()
}

pub fn available_acp_commands(
    catalog: &[atomcode_kernel::agent::CommandDescription],
) -> Vec<AvailableCommand> {
    adverts(catalog)
        .into_iter()
        .map(|a| {
            let mut advert = AvailableCommand::new(a.name, a.about);
            if let Some(hint) = a.hint {
                advert = advert.input(AvailableCommandInput::Unstructured(
                    UnstructuredCommandInput::new(hint),
                ));
            }
            advert
        })
        .collect()
}

/// The same ACP command subset as [`available_acp_commands`], but shaped for the
/// v2 wire (`Text` command input instead of v1's `Unstructured`). Sourced from
/// the single built-in command table so the v1 and v2 ads never diverge.
pub fn available_acp_commands_v2(
    catalog: &[atomcode_kernel::agent::CommandDescription],
) -> Vec<agent_client_protocol::schema::v2::AvailableCommand> {
    use agent_client_protocol::schema::v2::{
        AvailableCommand, AvailableCommandInput, TextCommandInput,
    };
    adverts(catalog)
        .into_iter()
        .map(|a| {
            let mut advert = AvailableCommand::new(a.name, a.about);
            if let Some(hint) = a.hint {
                advert = advert.input(AvailableCommandInput::Text(TextCommandInput::new(hint)));
            }
            advert
        })
        .collect()
}

/// Parse `/cmd arg` from a prompt. Returns `(canonical name, argument)` when
/// the input starts with `/` and names a known ACP command; `None` for
/// everything else (including unknown `/…` inputs), so the caller keeps the
/// kernel turn.
pub fn parse_slash_command(text: &str) -> Option<(&'static str, &str)> {
    let rest = text.trim_start();
    if !rest.starts_with('/') {
        return None;
    }
    let rest = &rest[1..];
    let (name, arg) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    // Case-insensitive, as the table it came from was: a client that sends
    // `/Status` means `/status`, and the criterion below has pinned that since
    // before the table moved here.
    ACP_COMMANDS
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(name))
        .map(|c| (c.name, arg))
}

/// The one gate both wires use to decide "run this locally, or send it to the
/// kernel as text".
///
/// It exists so the advertisement and the execution cannot drift apart again:
/// what `available_commands_update` names is what this returns `Some` for, on
/// every chain. A prompt carrying attachments is never intercepted — a local
/// handler would silently drop them.
pub fn interceptable_slash(text: &str, has_attachments: bool) -> Option<(&'static str, &str)> {
    if has_attachments {
        return None;
    }
    parse_slash_command(text)
}

/// Parse `/cmd arg` against the **agent's** catalog — the commands this channel
/// does not run itself.
///
/// Tried after [`parse_slash_command`], so a name this channel implements wins:
/// that is the one that runs when it sees it, and advertising said so. `None`
/// for everything else, including an unknown `/…`, which keeps its meaning: the
/// prompt reaches the model as typed.
pub fn parse_catalog_command<'a>(
    text: &'a str,
    catalog: &[atomcode_kernel::agent::CommandDescription],
) -> Option<(String, &'a str)> {
    let rest = text.trim_start().strip_prefix('/')?;
    let (name, arg) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    // All but `/todo <args>`: this channel shows the list, the session changes it.
    let shared = name.eq_ignore_ascii_case("todo") && !arg.is_empty();
    if !shared
        && ACP_COMMANDS
            .iter()
            .any(|c| c.name.eq_ignore_ascii_case(name))
    {
        return None;
    }
    catalog
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(name))
        .map(|c| (c.name.clone(), arg))
}

/// Run a parsed slash command against the session. Returns `Some(text)` when
/// the command was handled locally (the caller replies with the text and ends
/// the turn); `None` for commands this layer does not implement (the caller
/// keeps the kernel turn).
pub async fn execute_slash_command(
    cmd: &str,
    arg: &str,
    sessions: &Sessions,
    cx: &ConnectionTo<Client>,
    sid: &SessionId,
) -> Option<SlashReply> {
    let mut plan = None;
    let out = match cmd {
        "status" => status_text(sessions, sid).await,
        "usage" | "cost" => usage_text(sessions, sid).await,
        "context" => context_text(sessions, sid).await,
        // `add` and `clear` change the list, which is the session's own to do: they go
        // on to its command of the same name.
        "todo" if arg.trim().is_empty() => todo_text(sessions, sid).await,
        "undo" => match undo_text(sessions, sid, arg).await {
            Some(Ok(said)) => {
                plan = crate::acp::sessions::refresh_todos(sessions, sid).await;
                Some(said)
            }
            Some(Err(why)) => Some(why),
            None => None,
        },
        "compact" => compact_text(sessions, sid).await,
        "diff" => diff_text(sessions, sid, arg).await,
        "model" | "effort" | "build" | "auto" | "plan" => {
            set_config_text(cmd, arg, sessions, cx, sid).await
        }
        "help" => Some(help_text()),
        "config" => Some(config_text()),
        _ => return None,
    };
    let text = out.unwrap_or_else(|| t(Msg::AcpSessionGone).into_owned());
    Some(SlashReply { text, plan })
}

/// What a command run here answers with.
pub struct SlashReply {
    pub text: String,
    /// The plan as it stands, after a command that changed it: the editor shows
    /// the last one it was sent, so it has to be sent this one.
    pub plan: Option<Vec<TodoItem>>,
}

/// The select's current value id from the session catalog, if present.
fn select_current(catalog: &[SessionConfigOption], id: &str) -> Option<String> {
    catalog
        .iter()
        .find(|o| o.id.0.as_ref() == id)
        .and_then(|o| match &o.kind {
            SessionConfigKind::Select(select) => Some(select.current_value.0.as_ref().to_string()),
            _ => None,
        })
}

/// One line: used/window tokens + utilization + model, from the host.
async fn context_text(sessions: &Sessions, sid: &SessionId) -> Option<String> {
    let (control, session) = {
        let map = sessions.lock().await;
        let state = map.get(sid.0.as_ref())?;
        (state.control.clone(), state.native_id.clone())
    };
    let HostReply::Context {
        window,
        used,
        model,
        ..
    } = control
        .call(HostCommand::Context {
            session,
            prompt: false,
        })
        .await
        .ok()?
    else {
        return None;
    };
    Some(
        t(Msg::AcpContext {
            used: &used.to_string(),
            window: &window.to_string(),
            percent: &format!("{:.1}", percent(used, window)),
            model: &model,
        })
        .into_owned(),
    )
}

/// How full a window is, without dividing by a window nobody knows.
fn percent(used: u32, window: u32) -> f32 {
    if window == 0 {
        0.0
    } else {
        used as f32 / window as f32 * 100.0
    }
}

async fn status_text(sessions: &Sessions, sid: &SessionId) -> Option<String> {
    let (cwd, mode, effort, model, usage, control, session) = {
        let map = sessions.lock().await;
        let state = map.get(sid.0.as_ref())?;
        (
            state.cwd.display().to_string(),
            state.current_mode.label().to_string(),
            select_current(&state.config_options, REASONING_EFFORT_CONFIG_ID)
                .unwrap_or_else(|| t(Msg::AcpOffDefault).into_owned()),
            select_current(&state.config_options, MODEL_CONFIG_ID)
                .unwrap_or_else(|| t(Msg::AcpDefault).into_owned()),
            state.usage,
            state.control.clone(),
            state.native_id.clone(),
        )
    };
    let ctx_note = match control
        .call(HostCommand::Context {
            session,
            prompt: false,
        })
        .await
    {
        Ok(HostReply::Context { window, used, .. }) => t(Msg::AcpContextNote {
            used: &used.to_string(),
            window: &window.to_string(),
            percent: &format!("{:.1}", percent(used, window)),
        })
        .into_owned(),
        _ => String::new(),
    };
    Some(
        t(Msg::AcpStatus {
            mode: &mode,
            model: &model,
            cwd: &cwd,
            effort: &effort,
            prompt: &usage.0.to_string(),
            completion: &usage.1.to_string(),
            context: &ctx_note,
        })
        .into_owned(),
    )
}

async fn usage_text(sessions: &Sessions, sid: &SessionId) -> Option<String> {
    let usage = {
        let map = sessions.lock().await;
        map.get(sid.0.as_ref())?.usage
    };
    Some(
        t(Msg::AcpUsage {
            prompt: &usage.0.to_string(),
            completion: &usage.1.to_string(),
            total: &(usage.0 + usage.1).to_string(),
        })
        .into_owned(),
    )
}

/// The `todowrite` call the session writes for `/todo <args>`, for keeping this
/// channel's plan in step with it. `None` for what changes nothing.
pub fn todo_edit(args: &str) -> Option<String> {
    let args = args.trim();
    let (verb, rest) = args
        .split_once(char::is_whitespace)
        .map_or((args, ""), |(verb, rest)| (verb, rest.trim()));
    match verb.to_ascii_lowercase().as_str() {
        "add" if !rest.is_empty() => {
            Some(serde_json::json!({ "action": "add", "content": rest }).to_string())
        }
        "clear" => Some(r#"{"todos":[]}"#.to_string()),
        _ => None,
    }
}

async fn todo_text(sessions: &Sessions, sid: &SessionId) -> Option<String> {
    use atomcode_capabilities::tools::todo::render_todos_text;
    let todos = {
        let map = sessions.lock().await;
        let state = map.get(sid.0.as_ref())?;
        state.todos.clone()
    };
    if todos.is_empty() {
        Some(t(Msg::AcpNoPlan).into_owned())
    } else {
        Some(render_todos_text(&todos, false))
    }
}

/// `/undo` and `/undo N`.
///
/// The contract names a turn; this command counts backwards. So it asks for the
/// turns first and picks the Nth newest — the same two steps the host would
/// have to do anyway, done where the "Nth" lives. `/undo` with nothing after it
/// is the newest, which the contract expresses as no turn at all.
///
/// Observe the native session once, before asking for rewind points. A new
/// turn during that lookup must still make the host reject the undo as stale.
/// With no agent mounted there is no log to have seen anything of, and whether
/// the undo may go ahead is the host's to say (its `fresh`), not this channel's.
///
/// `None` when the session is gone, `Err` with the words for it when nothing was
/// taken back.
async fn undo_text(
    sessions: &Sessions,
    sid: &SessionId,
    arg: &str,
) -> Option<Result<String, String>> {
    let (control, session, based_on) = {
        let map = sessions.lock().await;
        let state = map.get(sid.0.as_ref())?;
        let seen = state
            .front_end
            .app()
            .and_then(|app| atomcode_harness::feed::Feed::find(&app, &state.native_id))
            .map_or(0, |agent| agent.session().last_seq());
        (state.control.clone(), state.native_id.clone(), seen)
    };
    Some(undo_from(control.as_ref(), session, based_on, arg).await)
}

async fn undo_from(
    control: &dyn atomcode_host_api::HostControl,
    session: String,
    based_on: atomcode_kernel::session::SeqNo,
    arg: &str,
) -> Result<String, String> {
    let arg = arg.trim();
    let turn = if arg.is_empty() {
        None
    } else {
        let Some(nth) = arg.parse::<usize>().ok().filter(|nth| *nth > 0) else {
            return Err(t(Msg::AcpUndoNumber).into_owned());
        };
        let points = match control
            .call(HostCommand::RewindPoints {
                session: session.clone(),
            })
            .await
        {
            Ok(HostReply::RewindPoints { mut points, .. }) => {
                // Counted back through the conversation, which has no undone turns.
                points.retain(|point| !point.undone);
                points
            }
            other => return Err(undo_failed(other)),
        };
        match points.get(nth - 1) {
            Some(point) => Some(point.turn),
            None => {
                return Err(t(Msg::AcpUndoOnly {
                    turns: &points.len().to_string(),
                })
                .into_owned())
            }
        }
    };
    match control
        .call(HostCommand::Undo {
            session,
            turn,
            based_on,
        })
        .await
    {
        Ok(HostReply::Undone { prompt, .. }) => Ok(match prompt {
            Some(text) => t(Msg::AcpUndoBefore {
                prompt: &first_line_capped(&text, 60),
            })
            .into_owned(),
            None => t(Msg::AcpUndoOne).into_owned(),
        }),
        other => Err(undo_failed(other)),
    }
}

/// Why an undo did not happen, in words rather than the host's own type.
fn undo_failed(answer: Result<HostReply, atomcode_host_api::HostError>) -> String {
    let why = match answer {
        Err(error) => crate::tui_rewind::said(error),
        Ok(reply) => {
            tracing::warn!(?reply, "acp: the host answered an undo with something else");
            t(Msg::AcpUndoUnknownAnswer).into_owned()
        }
    };
    t(Msg::AcpUndoFailed { why: &why }).into_owned()
}

/// A prompt's first line, short enough for one line of output.
fn first_line_capped(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max {
        return line.to_string();
    }
    line.chars().take(max).collect::<String>() + "…"
}

async fn compact_text(sessions: &Sessions, sid: &SessionId) -> Option<String> {
    let (commands, cwd) = {
        let map = sessions.lock().await;
        let state = map.get(sid.0.as_ref())?;
        (state.commands.clone(), state.cwd.clone())
    };
    // The kernel compacts the session snapshot; focus is provider-specific and
    // rarely used — default to the whole conversation.
    match commands.send(AgentCommand::Compact { focus: None }) {
        Ok(()) => Some(
            t(Msg::AcpCompactRequested {
                cwd: &cwd.display().to_string(),
            })
            .into_owned(),
        ),
        Err(e) => Some(
            t(Msg::AcpCompactFailed {
                error: &e.to_string(),
            })
            .into_owned(),
        ),
    }
}

async fn diff_text(sessions: &Sessions, sid: &SessionId, arg: &str) -> Option<String> {
    let cwd = {
        let map = sessions.lock().await;
        map.get(sid.0.as_ref())?.cwd.clone()
    };
    let mut cmd = std::process::Command::new("git");
    cmd.arg("diff").arg("--stat").current_dir(&cwd);
    if !arg.is_empty() {
        cmd.arg("--").arg(arg.trim());
    }
    let raw = cmd
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(o.stdout.as_slice()).into_owned())
        .unwrap_or_default();
    let trimmed: String = raw.chars().take(2000).collect();
    if trimmed.trim().is_empty() {
        Some(t(Msg::AcpNoChanges).into_owned())
    } else {
        Some(trimmed)
    }
}

async fn set_config_text(
    cmd: &str,
    arg: &str,
    sessions: &Sessions,
    cx: &ConnectionTo<Client>,
    sid: &SessionId,
) -> Option<String> {
    let (config_id, value) = match cmd {
        "model" => (MODEL_CONFIG_ID, arg),
        "effort" => (REASONING_EFFORT_CONFIG_ID, arg),
        // Mode switches ride the same config-option path as the `mode` option
        // in the session catalog, so `current_mode_update` + catalog state
        // stay consistent with `session/set_config_option`.
        "build" => (MODE_CONFIG_ID, RuntimeMode::Build.wire()),
        "auto" => (MODE_CONFIG_ID, RuntimeMode::Auto.wire()),
        _ => (MODE_CONFIG_ID, RuntimeMode::Plan.wire()),
    };
    let req = SetSessionConfigOptionRequest::new(
        sid.clone(),
        config_id,
        SessionConfigOptionValue::value_id(value.to_string()),
    );
    match handle_set_session_config_option(sessions, cx, &req).await {
        Ok(_) => Some(
            t(Msg::AcpApplied {
                command: cmd,
                value,
            })
            .into_owned(),
        ),
        Err(e) => Some(format!("/{cmd}: {e}")),
    }
}

/// Map the session's derived todo list to the ACP v1 `plan` update.
///
/// Clients replace the whole plan on every update, so this carries the full
/// list with current statuses. Todos have no priority concept — every entry is
/// reported as `low` (a stable `PlanEntryPriority` is required on the wire).
pub fn plan_update_from_todos(todos: &[TodoItem]) -> SessionUpdate {
    use agent_client_protocol::schema::v1::{Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus};
    let entries = todos
        .iter()
        .map(|todo| {
            let status = match todo.status {
                TodoStatus::Completed => PlanEntryStatus::Completed,
                TodoStatus::InProgress => PlanEntryStatus::InProgress,
                TodoStatus::Pending => PlanEntryStatus::Pending,
            };
            PlanEntry::new(todo.content.clone(), PlanEntryPriority::Low, status)
        })
        .collect();
    SessionUpdate::Plan(Plan::new(entries))
}

/// Map the session's derived todo list to the ACP v2 `plan_update`.
///
/// v2 plans are identified by a stable `planId` and every update carries the
/// full item list (clients replace the plan by id). Todos have no priority
/// concept, so each entry is `low` — the same stance as the v1 `plan` mapping.
/// `plan_id` must be stable for the session's lifetime (one todo list = one plan).
pub fn plan_update_from_todos_v2(
    todos: &[TodoItem],
    plan_id: &str,
) -> agent_client_protocol::schema::v2::SessionUpdate {
    use agent_client_protocol::schema::v2::{
        PlanEntry, PlanEntryPriority, PlanEntryStatus, PlanUpdate, PlanUpdateContent,
    };
    let entries = todos
        .iter()
        .map(|todo| {
            let status = match todo.status {
                TodoStatus::Completed => PlanEntryStatus::Completed,
                TodoStatus::InProgress => PlanEntryStatus::InProgress,
                TodoStatus::Pending => PlanEntryStatus::Pending,
            };
            PlanEntry::new(todo.content.clone(), PlanEntryPriority::Low, status)
        })
        .collect();
    agent_client_protocol::schema::v2::SessionUpdate::PlanUpdate(PlanUpdate::new(
        PlanUpdateContent::items(plan_id, entries),
    ))
}

/// `/help` output — the ACP-usable subset of the single command table.
fn help_text() -> String {
    let mut out = t(Msg::AcpAvailableCommands).into_owned();
    for c in ACP_COMMANDS {
        out.push_str(&format!("  /{} - {}\n", c.name, t(c.desc)));
    }
    out
}

/// `/config` output — where the config file lives (no config handle on the
/// ACP session, so this mirrors the TUI's path report).
fn config_text() -> String {
    let path = atomcode_coding::config::product_dirs_from_env()
        .user()
        .join("config.toml");
    t(Msg::AcpConfigPath {
        path: &path.display().to_string(),
        variable: atomcode_config::distribution::HOME_ENV,
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What this channel says to a person follows the interface language, the
    /// command descriptions an editor lists included.
    #[test]
    fn an_editor_is_answered_in_the_interface_language() {
        let chinese = |text: &str| text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
        for command in ACP_COMMANDS {
            assert!(chinese(&t(command.desc)), "{}", command.name);
        }
        for advert in available_acp_commands(&[]) {
            assert!(chinese(&advert.description), "{}", advert.name);
        }
        assert!(help_text().starts_with("可用命令"), "{}", help_text());
        assert!(config_text().starts_with("配置文件"), "{}", config_text());
    }

    #[test]
    fn acp_catalog_is_sorted_and_filtered() {
        let catalog = available_acp_commands(&[]);
        let names: Vec<&str> = catalog.iter().map(|c| c.name.as_str()).collect();
        for expected in ["status", "plan", "todo", "help", "build", "effort"] {
            assert!(names.contains(&expected), "missing {expected}: {names:?}");
        }
        for forbidden in ["login", "quit", "think", "keys", "webui"] {
            assert!(
                !names.contains(&forbidden),
                "{forbidden} must stay off the ACP channel: {names:?}"
            );
        }
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "advertised commands sorted by name");
    }

    #[test]
    fn slash_parse_recognizes_acp_commands_only() {
        assert_eq!(parse_slash_command("/status"), Some(("status", "")));
        assert_eq!(parse_slash_command("/undo 3"), Some(("undo", "3")));
        assert_eq!(parse_slash_command("/Status"), Some(("status", "")));
        assert_eq!(
            parse_slash_command("/model qwen-max"),
            Some(("model", "qwen-max"))
        );
        // Unknown `/…` inputs keep the turn (no acp entry).
        assert_eq!(parse_slash_command("plain text"), None);
        assert_eq!(parse_slash_command("/nope"), None);
        // Known commands that are not ACP-enabled also fall through.
        assert_eq!(parse_slash_command("/login"), None);
        assert_eq!(parse_slash_command("/think"), None);
    }

    #[test]
    fn every_advertised_command_is_interceptable_on_both_wires() {
        // The advertisement is a promise: a name `available_commands_update`
        // sends must be one the receiving chain runs itself. #1888 was exactly
        // that promise broken — `compact` was advertised while the v2 chain
        // forwarded the text to the kernel, so `/compact` became a question
        // about compaction instead of a compaction.
        for name in available_acp_commands_v2(&[])
            .into_iter()
            .map(|command| command.name)
        {
            assert_eq!(
                interceptable_slash(&format!("/{name}"), false).map(|(found, _)| found.to_string()),
                Some(name.clone()),
                "advertised v2 `/{name}` must be run locally"
            );
        }
        for name in available_acp_commands(&[])
            .into_iter()
            .map(|command| command.name)
        {
            assert_eq!(
                interceptable_slash(&format!("/{name}"), false).map(|(found, _)| found.to_string()),
                Some(name.clone()),
                "advertised v1 `/{name}` must be run locally"
            );
        }
    }

    #[test]
    fn an_attachment_bearing_prompt_is_never_intercepted() {
        // A local handler cannot deliver images/resources, so such a prompt
        // must reach the kernel whole.
        assert_eq!(interceptable_slash("/compact", true), None);
        assert_eq!(
            interceptable_slash("/compact", false),
            Some(("compact", ""))
        );
        // Unknown `/…` is ordinary text for the model.
        assert_eq!(interceptable_slash("/nope", false), None);
    }

    #[test]
    fn todos_map_to_plan_update() {
        use atomcode_capabilities::tools::todo::{TodoItem, TodoStatus};
        let todos = vec![
            TodoItem {
                content: "a".into(),
                status: TodoStatus::Pending,
            },
            TodoItem {
                content: "b".into(),
                status: TodoStatus::InProgress,
            },
            TodoItem {
                content: "c".into(),
                status: TodoStatus::Completed,
            },
        ];
        let update = plan_update_from_todos(&todos);
        let json = serde_json::to_value(&update).unwrap();
        assert_eq!(json["sessionUpdate"], "plan");
        let entries = json["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["content"], "a");
        assert_eq!(entries[0]["status"], "pending");
        assert_eq!(entries[1]["status"], "in_progress");
        assert_eq!(entries[2]["status"], "completed");
        assert_eq!(entries[0]["priority"], "low");
    }

    /// `/undo N` counts backwards; the contract names a turn. The translation
    /// happens here, where "the Nth one back" is said.
    ///
    /// The ordering is the whole risk: the host lists rewind points **newest
    /// first**, so `/undo 1` is the first entry and `/undo 2` the second. Read
    /// the list the other way round and every undo goes to the wrong turn while
    /// still looking like it worked.
    #[tokio::test]
    async fn undo_counts_backwards_and_the_contract_names_the_turn() {
        use crate::acp::sessions::RecordingHost;
        let host = RecordingHost::default();
        let point = |turn: u64, prompt: &str| atomcode_host_api::RewindPoint {
            turn,
            prompt: prompt.to_string(),
            file_totals: None,
            changes: Vec::new(),
            code: false,
            undone: turn == 11,
        };
        host.replies.lock().unwrap().extend([
            atomcode_host_api::HostReply::RewindPoints {
                // Newest first, as the host lists them.
                points: vec![
                    point(11, "撤掉的那句"),
                    point(9, "第三句"),
                    point(7, "第二句"),
                    point(5, "第一句"),
                ],
                code_unavailable: None,
            },
            atomcode_host_api::HostReply::Undone {
                prompt: Some("第三句".into()),
                restored_files: Vec::new(),
            },
        ]);

        // `1` on purpose: with an odd list, "the 2nd from the front" and "the
        // 2nd from the back" are the same entry, so a criterion written that way
        // passes whichever way the list is read. The first entry is the one
        // that tells them apart — newest is 9, oldest is 5.
        let said = undo_from(&host, "n1".into(), 42, "1")
            .await
            .expect("the host undid it");
        assert!(said.contains("第三句"), "{said}");
        let asked = host.asked.lock().unwrap();
        assert!(matches!(
            asked.first(),
            Some(atomcode_host_api::HostCommand::RewindPoints { .. })
        ));
        assert_eq!(
            asked.get(1),
            Some(&atomcode_host_api::HostCommand::Undo {
                session: "n1".into(),
                // The NEWEST. Read the list the other way and this is 5.
                turn: Some(9),
                based_on: 42,
            })
        );
    }

    /// `/undo` with nothing after it is the newest turn, which the contract
    /// says by naming no turn at all — so it does not ask for the list.
    #[tokio::test]
    async fn undo_with_no_argument_names_no_turn() {
        use crate::acp::sessions::RecordingHost;
        let host = RecordingHost::default();
        host.replies
            .lock()
            .unwrap()
            .push_back(atomcode_host_api::HostReply::Undone {
                prompt: None,
                restored_files: Vec::new(),
            });
        undo_from(&host, "n1".into(), 23, "")
            .await
            .expect("the host undid it");
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![atomcode_host_api::HostCommand::Undo {
                session: "n1".into(),
                turn: None,
                based_on: 23,
            }],
            "no list is asked for when no Nth is named"
        );
    }

    /// With no agent mounted there is nothing to have been seen, and whether an
    /// undo may go ahead is the host's to say — not this channel's, which used to
    /// answer that the session was gone.
    #[tokio::test]
    async fn undo_without_a_mounted_agent_leaves_the_answer_to_the_host() {
        use crate::acp::sessions::{test_support::sessions_with, RecordingHost};
        let sessions = sessions_with(vec![("acp-n1", "/work")]);
        let host = std::sync::Arc::new(RecordingHost::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(atomcode_host_api::HostReply::Undone {
                prompt: Some("question".into()),
                restored_files: Vec::new(),
            });
        sessions.lock().await.get_mut("acp-n1").unwrap().control = host.clone();
        assert_eq!(
            undo_text(&sessions, &SessionId::new("acp-n1"), "").await,
            Some(Ok("撤销：已退回到「question」之前".to_string()))
        );
        assert!(matches!(
            host.asked.lock().unwrap().as_slice(),
            [atomcode_host_api::HostCommand::Undo { based_on: 0, .. }]
        ));
        assert_eq!(
            undo_text(&sessions, &SessionId::new("acp-gone"), "").await,
            None
        );
    }

    #[tokio::test]
    async fn an_undo_that_cannot_happen_says_why_in_words() {
        use atomcode_host_api::HostError;
        let host = crate::acp::sessions::RecordingHost::default();
        for arg in ["abc", "0", "-1", "1 2"] {
            assert_eq!(
                undo_from(&host, "n1".into(), 1, arg).await,
                Err("撤销：N 必须是大于等于 1 的数字".to_string()),
                "{arg}"
            );
        }
        assert!(host.asked.lock().unwrap().is_empty());
        for error in [
            HostError::Stale { current: 34 },
            HostError::Unavailable,
            HostError::UndoOutOfRange {
                requested: 0,
                available: 0,
            },
            HostError::RewindPointNotFound { turn: 3 },
        ] {
            let kind = format!("{error:?}");
            let kind = kind.split([' ', '{']).next().unwrap().to_string();
            let said = undo_failed(Err(error));
            assert!(!said.contains(&kind) && !said.contains("Err("), "{said}");
        }
    }

    /// What this channel advertises is what it can actually run.
    ///
    /// The table moved here from the old front end's `acp: true` column
    /// (plan M6.3). Two things had to survive the move and neither was checked
    /// before: the wire-visible set must not shift under a client, and an
    /// advertisement must correspond to a handler — the old arrangement could
    /// A name this channel runs itself wins over the agent's, both ways.
    ///
    /// Advertising the agent's sentence for a command this file intercepts
    /// would describe something the client will never get; handing such a name
    /// to the agent would run something the client did not ask for. One rule,
    /// checked on both sides of it.
    #[test]
    fn a_name_this_channel_runs_is_this_channels_both_ways() {
        use atomcode_kernel::agent::{CommandDescription, CommandTarget};
        let catalog = vec![
            CommandDescription {
                name: "goal".into(),
                usage: Some("<要什么>".into()),
                summary: "让这个会话自己干到某个目标".into(),
                target: CommandTarget::Session,
                ..Default::default()
            },
            CommandDescription {
                name: "status".into(),
                usage: None,
                summary: "agent 自己那份说明".into(),
                target: CommandTarget::Session,
                ..Default::default()
            },
        ];

        let advertised = available_acp_commands(&catalog);
        let names: Vec<&str> = advertised.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains(&"goal"), "{names:?}");
        assert_eq!(
            names.iter().filter(|n| **n == "status").count(),
            1,
            "one name, once: {names:?}"
        );
        assert!(names.windows(2).all(|w| w[0] <= w[1]), "sorted: {names:?}");
        assert_eq!(
            advertised
                .iter()
                .find(|c| c.name == "status")
                .map(|c| c.description.clone()),
            Some("查看会话状态".into()),
            "the local sentence stays for the local command"
        );
        assert_eq!(
            advertised
                .iter()
                .find(|c| c.name == "goal")
                .map(|c| c.description.clone()),
            Some("让这个会话自己干到某个目标".into()),
            "and the agent's comes across for the agent's"
        );
        assert_eq!(
            names,
            available_acp_commands_v2(&catalog)
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            "v1 and v2 advertise the same set"
        );

        assert_eq!(
            parse_catalog_command("/goal ship it", &catalog),
            Some(("goal".to_string(), "ship it"))
        );
        assert_eq!(
            parse_catalog_command("/Goal ship it", &catalog).map(|(n, _)| n),
            Some("goal".to_string()),
            "the same case-insensitivity the local table has"
        );
        assert_eq!(
            parse_catalog_command("/status", &catalog),
            None,
            "a name this channel runs is not handed to the agent"
        );
        assert_eq!(parse_catalog_command("/nobody-has-this", &catalog), None);
        assert_eq!(parse_catalog_command("just talking", &catalog), None);
    }

    /// flag a row `acp: true` in one crate while the arm that runs it lives in
    /// another, and nothing would have noticed.
    #[test]
    fn the_advertised_commands_are_the_ones_acp_can_actually_run() {
        // The set as it was advertised before the table moved, in wire order.
        let before = [
            "auto", "build", "compact", "config", "context", "cost", "diff", "effort", "help",
            "model", "plan", "status", "todo", "undo", "usage",
        ];
        let advertised = available_acp_commands(&[]);
        let now: Vec<&str> = advertised.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(now, before, "the advertised set moved crates, not contents");
        // v1 and v2 advertise the same commands; only the input shape differs.
        let v2: Vec<String> = available_acp_commands_v2(&[])
            .iter()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(v2, before, "v1 and v2 must advertise the same set");

        // And every one of them parses back to a name this file dispatches.
        // `execute_slash_command` needs a session, so this asserts the arm
        // exists by name rather than by running it — which is the half the
        // cross-crate arrangement could get wrong.
        let dispatched = [
            "status", "usage", "cost", "context", "todo", "undo", "compact", "diff", "model",
            "effort", "build", "auto", "plan", "help", "config",
        ];
        for name in before {
            let typed = format!("/{name} x");
            assert_eq!(
                parse_slash_command(&typed).map(|(n, _)| n),
                Some(name),
                "`/{name}` is advertised but does not parse"
            );
            assert!(
                dispatched.contains(&name),
                "`/{name}` is advertised with no arm to run it"
            );
        }
        // Something nobody advertises falls through to the model rather than
        // being swallowed.
        assert_eq!(parse_slash_command("/nope"), None);
    }
}
