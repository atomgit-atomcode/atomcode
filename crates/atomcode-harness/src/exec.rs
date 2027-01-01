//! Running one tool call, as a free function.
//!
//! It lives outside the loop so a scheduling plugin can reach it. The loop's own
//! terminal calls it in a line; `tool-exec-parallel` calls it from inside a
//! `FuturesOrdered`; a remote executor would call it on the other side of a
//! socket. All three go through the same `tools/execute` waterfall, so approval,
//! permission rules, plan mode and the loop guard apply identically no matter
//! who scheduled the call.

use std::path::PathBuf;
use std::sync::Arc;

use atomcode_kernel::tool::{ProgressSink, Tool, ToolContext, ToolResult};
use atomcode_plexus::Context;
use futures::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use crate::events::{ToolExec, ToolsExecute};
use crate::seams::ToolsSvc;

const MALFORMED_TOOL_NAME: &str = "Tool call not executed: the tool name contains an argument markup tag. Retry using an exact name from the available tool definitions and put parameters in the arguments field. If this tool is optional, continue without it.";

// Scope follows the actual execution future, including concurrent tools. Only
// a real driver answer for this call and these exact bytes can satisfy its ask.
struct Review {
    call: atomcode_kernel::tool::ToolCall,
    reason: Option<String>,
    explicit: bool,
    nested: bool,
    answered: std::sync::atomic::AtomicBool,
    edit: Option<Arc<std::sync::OnceLock<String>>>,
}
tokio::task_local! { static REVIEW: Review; }

// A policy can refuse a call before dispatch. Only an actual lookup failure
// caused by markup in the name counts toward the malformed-round fuse.
tokio::task_local! {
    static MALFORMED_REJECTIONS: std::cell::RefCell<std::collections::HashSet<String>>;
}

pub(crate) async fn observe_malformed_rejections<T>(
    work: impl std::future::Future<Output = T>,
) -> (T, std::collections::HashSet<String>) {
    MALFORMED_REJECTIONS
        .scope(Default::default(), async {
            let result = work.await;
            (result, MALFORMED_REJECTIONS.with(|ids| ids.take()))
        })
        .await
}

tokio::task_local! { static LIVE_OUTPUT_CALL: Option<(String, Context)>; }

/// True only inside the reviewed native body for this call, when neither the
/// actual waterfall nor a tool dispatcher can replace its result. A service
/// installed while the process runs closes the output path for later samples.
pub fn can_publish_nested_output(id: &str) -> bool {
    LIVE_OUTPUT_CALL
        .try_with(|scope| {
            scope.as_ref().is_some_and(|(call, ctx)| {
                call == id && ctx.service::<crate::seams::ToolDispatchSvc>().is_none()
            })
        })
        .unwrap_or(false)
}

pub(crate) fn is_nested_call(id: &str) -> bool {
    REVIEW
        .try_with(|review| review.nested && review.call.id == id)
        .unwrap_or(false)
}

pub(crate) fn requires_one_call_review(call: &atomcode_kernel::tool::ToolCall) -> bool {
    REVIEW
        .try_with(|review| {
            review.explicit
                && review.call.id == call.id
                && review.call.name == call.name
                && review.call.arguments == call.arguments
        })
        .unwrap_or(false)
}

/// Keep display-only arguments (notably intent) for unchanged commands, but
/// never show the original proposal in place of a command the user changed.
pub fn bash_command_changed(proposed: &str, started: &atomcode_kernel::tool::ToolCall) -> bool {
    if started.name != "bash" || proposed == started.arguments {
        return false;
    }
    let parse = |args: &str| serde_json::from_str::<serde_json::Value>(args).ok();
    let (original, actual) = (parse(proposed), parse(&started.arguments));
    actual.as_ref().is_some_and(|args| {
        args["command"].is_string()
            && original.as_ref().and_then(|a| a.get("command")) != Some(&args["command"])
    })
}

/// Offer only on the original, pre-execution arguments. A nested operation or
/// hook rewrite must not be able to edit its enclosing call.
pub(crate) fn command_editor(
    payload: &serde_json::Value,
) -> Option<Arc<std::sync::OnceLock<String>>> {
    REVIEW
        .try_with(|r| {
            (payload["call_id"] == r.call.id
                && payload["tool"] == "bash"
                && payload["args"] == r.call.arguments)
                .then(|| r.edit.clone())
                .flatten()
        })
        .ok()
        .flatten()
}

pub(crate) fn add_review_reason(payload: &mut serde_json::Value) -> bool {
    REVIEW
        .try_with(|review| {
            if payload["call_id"] != review.call.id
                || payload["tool"] != review.call.name
                || payload["args"] != review.call.arguments
            {
                return false;
            }
            let Some(reason) = &review.reason else {
                return false;
            };
            let combined = match payload["reason"].as_str() {
                Some(existing) if existing != reason => format!("{existing}\n{reason}"),
                _ => reason.clone(),
            };
            if review.explicit {
                payload["requires_explicit_approval"] = true.into();
            }
            payload["reason"] = serde_json::Value::String(combined);
            true
        })
        .unwrap_or(false)
}

pub(crate) fn record_review_answer(answer: &serde_json::Value) {
    use atomcode_capabilities::tools::PermissionDecision;
    if matches!(
        PermissionDecision::from_value(answer),
        PermissionDecision::AllowOnce | PermissionDecision::AllowAlways
    ) {
        let _ = REVIEW.try_with(|r| r.answered.store(true, std::sync::atomic::Ordering::Relaxed));
    }
}

/// An earlier native gate can collect both decisions in a single matching prompt.
async fn confirm_explicit_call(
    call: &atomcode_kernel::tool::ToolCall,
    ctx: &ToolContext,
    reason: &str,
) -> Result<(), &'static str> {
    use atomcode_capabilities::tools::{PermissionDecision, APPROVAL_KIND};
    let answered = REVIEW
        .try_with(|review| {
            if review.call.id != call.id
                || review.call.name != call.name
                || review.call.arguments != call.arguments
            {
                return Err("tool changed after review preparation");
            }
            Ok(review.answered.load(std::sync::atomic::Ordering::Relaxed))
        })
        .map_err(|_| "missing operation review")??;
    if answered {
        return Ok(());
    }
    let payload = serde_json::json!({
        "call_id":call.id, "tool":call.name, "args":call.arguments,
        "reason":reason, "allow_all_bash":false, "requires_explicit_approval":true
    });
    let answer = ctx.request(APPROVAL_KIND, payload).await;
    match PermissionDecision::from_value(&answer) {
        PermissionDecision::AllowOnce | PermissionDecision::AllowAlways => Ok(()),
        _ => Err("tool approval denied"),
    }
}

/// The model's request remains in the assistant event. Resolve and normalize
/// its execution copy once, including when the scheduler queues it for later.
pub(crate) struct ResolvedCall {
    exec: ToolExec,
    tool: Option<Arc<dyn Tool>>,
}

impl ResolvedCall {
    pub(crate) fn new(ctx: &Context, mut exec: ToolExec) -> Self {
        let call = &mut exec.call;
        let tool = ctx
            .service::<ToolsSvc>()
            .and_then(|tools| tools.get(&call.name));
        if let Some(tool) = &tool {
            if let Some(repair) = ctx.service::<crate::plugins::policy::RepairArgs>() {
                call.arguments = repair(tool.name(), &call.arguments);
            } else if ctx
                .service::<crate::seams::ToolDispatchSvc>()
                .is_some_and(|w| w.applies(tool))
            {
                // Wrapped tools require valid JSON even without the repair row.
                call.arguments =
                    atomcode_capabilities::tools::repair_tool_args(tool.name(), &call.arguments);
            }
            atomcode_capabilities::tools::repair::repair_schema_args(&mut call.arguments, || {
                tool.parameters_schema()
            });
        }
        Self { exec, tool }
    }

    pub(crate) fn parallel_safe(&self) -> bool {
        self.tool
            .as_ref()
            .is_some_and(|tool| tool.parallel_safe(&self.exec.call.arguments))
    }

    pub(crate) async fn run(
        self,
        ctx: &Context,
        cancel: CancellationToken,
        cwd: PathBuf,
    ) -> ToolResult {
        self.run_scheduled(ctx, cancel, cwd, true).await
    }

    pub(crate) async fn run_scheduled(
        self,
        ctx: &Context,
        cancel: CancellationToken,
        cwd: PathBuf,
        exclusive: bool,
    ) -> ToolResult {
        use atomcode_capabilities::tools::approval::editable_command;
        use atomcode_config::i18n::{t, Msg};

        // An edited read could be a write. Never change the command under
        // the parallel scheduler's shared read lock.
        let args = (exclusive && self.exec.call.name == "bash")
            .then(|| serde_json::from_str::<serde_json::Value>(&self.exec.call.arguments).ok())
            .flatten()
            .filter(|v| {
                v.get("dsh_batch").is_none() && v["command"].as_str().is_some_and(editable_command)
            });
        let Some(mut args) = args else {
            return execute(ctx, cancel, cwd, self, true, None, None).await;
        };
        let mut replacement = Self {
            exec: self.exec.clone(),
            tool: self.tool.clone(),
        };
        let edit = Arc::new(std::sync::OnceLock::new());
        let result = execute(
            ctx,
            cancel.clone(),
            cwd.clone(),
            self,
            true,
            None,
            Some(edit.clone()),
        )
        .await;
        let Some(command) = edit.get() else {
            return result;
        };
        // Re-enter the entire policy waterfall with no inherited authorization.
        // Keep the same tool instance, cancellation token and call id. A fresh
        // per-call confirmation is mandatory even for a benign replacement.
        args["command"] = command.clone().into();
        replacement.exec.call.arguments = args.to_string();
        replacement.exec.authorization = crate::events::Authorization::No;
        let mut result = execute(
            ctx,
            cancel,
            cwd,
            replacement,
            true,
            Some(&t(Msg::ApprovalReviewCommand)),
            None,
        )
        .await;
        // The model still sees its original tool call. Do not let it mistake
        // replacement output for success of that call, or echo user input.
        result
            .content
            .insert_str(0, &format!("[{}]\n", t(Msg::ApprovalCommandReplaced)));
        result
    }
}

/// Run one call through the `tools/execute` waterfall.
///
/// A denial is a *result*, not an error: the model has to see why its call did
/// not run, and the history has to stay pairable.
pub async fn execute_one(
    agent_ctx: &Context,
    cancel: CancellationToken,
    working_dir: PathBuf,
    exec: ToolExec,
) -> ToolResult {
    if cancel.is_cancelled() {
        return error_result(&exec.call.id, "(cancelled before it started)");
    }
    ResolvedCall::new(agent_ctx, exec)
        .run(agent_ctx, cancel, working_dir)
        .await
}

/// Run a host service operation on behalf of a plugin through the same tool
/// gates. Its enclosing call owns the model transcript and recovery receipt.
pub async fn execute_nested(
    agent_ctx: &Context,
    cancel: CancellationToken,
    working_dir: PathBuf,
    exec: ToolExec,
    instance: std::sync::Arc<dyn atomcode_kernel::tool::Tool>,
    explicit_review: Option<&'static str>,
) -> ToolResult {
    if cancel.is_cancelled() {
        return error_result(&exec.call.id, "(cancelled before it started)");
    }
    let resolved = ResolvedCall::new(agent_ctx, exec);
    if !resolved
        .tool
        .as_ref()
        .is_some_and(|t| Arc::ptr_eq(t, &instance))
    {
        return error_result(
            &resolved.exec.call.id,
            "nested tool replaced before execution",
        );
    }
    execute(
        agent_ctx,
        cancel,
        working_dir,
        resolved,
        false,
        explicit_review,
        None,
    )
    .await
}

fn dispatch_is_current(
    ctx: &Context,
    expected: &Option<std::sync::Arc<dyn crate::seams::ToolDispatch>>,
) -> bool {
    match (expected, ctx.service::<crate::seams::ToolDispatchSvc>()) {
        (Some(expected), Some(live)) => std::sync::Arc::ptr_eq(expected, &live),
        (None, None) => true,
        _ => false,
    }
}

async fn execute(
    agent_ctx: &Context,
    cancel: CancellationToken,
    working_dir: PathBuf,
    resolved: ResolvedCall,
    model_call: bool,
    explicit_review: Option<&str>,
    edit: Option<Arc<std::sync::OnceLock<String>>>,
) -> ToolResult {
    let ResolvedCall {
        mut exec,
        tool: expected_tool,
    } = resolved;
    let ctx = agent_ctx.clone();
    let session = crate::agent::scoped(agent_ctx).service::<crate::seams::SessionSvc>();
    let recovery = agent_ctx
        .service::<crate::plugins::recovery::Progress>()
        .filter(|_| model_call);
    if cancel.is_cancelled() {
        return error_result(&exec.call.id, "(cancelled before it started)");
    }
    // A queued call may have waited behind another mutation. Never prepare or
    // reuse a receipt for a tool detached while the call was waiting.
    if let Some(expected) = &expected_tool {
        if !ctx
            .service::<ToolsSvc>()
            .and_then(|t| t.get(&exec.call.name))
            .is_some_and(|live| Arc::ptr_eq(&live, expected))
        {
            return error_result(&exec.call.id, "tool replaced before execution");
        }
    }
    let original_id = exec.call.id.clone();
    let wrapper = ctx.service::<crate::seams::ToolDispatchSvc>();
    if let (Some(progress), Some(log), Some(tool)) = (&recovery, &session, expected_tool.as_ref()) {
        if let Some(receipt) = progress.reuse(log, tool, &exec.call, &working_dir) {
            if wrapper.as_ref().is_some_and(|w| w.applies(tool)) {
                return error_result(
                    &exec.call.id,
                    "already executed; current tool policy cannot verify the saved result",
                );
            }
            // The existing receipt may be reused when no live result filter applies.
            return receipt;
        }
    }
    // Only the execution terminal can certify success. A policy's synthetic
    // result must never become proof that an operation actually ran.
    let proof = std::sync::Arc::new(std::sync::Mutex::new(None));
    let executed = proof.clone();
    let turn = exec.turn;
    let round = exec.round;
    let mut prepared = None;
    if let (Some(wrapper), Some(tool)) = (&wrapper, expected_tool.as_ref()) {
        if wrapper.applies(tool) {
            let preparation = tokio::select! {
                result = wrapper.prepare(&exec.call, tool) => result,
                _ = cancel.cancelled() => return error_result(&exec.call.id, "cancelled before tool preparation"),
            };
            match preparation {
                Ok(Some(value)) => prepared = Some((value, exec.call.clone(), tool.clone())),
                Ok(None) => {}
                Err(reason) => return error_result(&exec.call.id, &reason),
            }
        }
    }
    // A call no tool answers to is refused below, before anything runs.
    let host_reason = ctx
        .service::<crate::seams::CallReviewSvc>()
        .zip(expected_tool.as_ref())
        .and_then(|(policy, tool)| policy.reason(&working_dir, tool.as_ref()));
    let explicit_review = match (explicit_review, host_reason) {
        (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
        (Some(a), None) => Some(a.to_owned()),
        (None, b) => b,
    };
    let review = if edit.is_some() || !model_call || prepared.is_some() || explicit_review.is_some()
    {
        let reason = prepared.as_ref().and_then(|(p, _, _)| p.ask_reason.clone());
        let reason = match (reason, explicit_review.as_deref()) {
            (Some(reason), Some(required)) => Some(format!("{reason}\n{required}")),
            (reason, required) => reason.or_else(|| required.map(str::to_owned)),
        };
        Some(Review {
            call: exec.call.clone(),
            reason,
            explicit: explicit_review.is_some(),
            nested: !model_call,
            edit: edit.clone(),
            answered: false.into(),
        })
    } else {
        None
    };
    // Preparation, execution and result release belong to one dispatch service.
    // A hot replacement can install a policy even when preparation saw no service.
    let expected_dispatch = wrapper.clone();
    // Around-listeners may delegate more than once and do async work after the
    // terminal. Recheck each unwrapped instance before releasing their result.
    let unwrapped = wrapper
        .as_ref()
        .filter(|_| prepared.is_none())
        .map(|_| std::sync::Arc::new(std::sync::Mutex::new(Vec::new())));
    let unwrapped_at_release = unwrapped.clone();
    let prepared = prepared.map(std::sync::Arc::new);
    let execute = agent_ctx.waterfall_with_result_wrappers::<ToolsExecute, _>(
        &mut exec,
        move |exec, wraps_result| {
            let ctx = ctx.clone();
            let executed = executed.clone();
            let cancel = cancel.clone();
            let working_dir = working_dir.clone();
            // The call as it stands AFTER the gates, arguments and all.
            let call = exec.call.clone();
            let (exec_turn, exec_round) = (exec.turn, exec.round);
            let prepared = prepared.clone();
            let wrapper = wrapper.clone();
            let expected_tool = expected_tool.clone();
            let unwrapped = unwrapped.clone();
            let explicit_review = explicit_review.clone();
            Box::pin(async move {
                if REVIEW
                    .try_with(|r| r.edit.as_ref().is_some_and(|e| e.get().is_some()))
                    .unwrap_or(false)
                {
                    return error_result(&call.id, "original command withdrawn");
                }
                let Some(toolbox) = ctx.service::<ToolsSvc>() else {
                    return error_result(&call.id, "no tool catalog is mounted");
                };
                let Some(tool) = toolbox.get(&call.name) else {
                    if malformed_tool_name(&call.name) {
                        let _ = MALFORMED_REJECTIONS
                            .try_with(|ids| ids.borrow_mut().insert(call.id.clone()));
                    }
                    return error_result(
                        &call.id,
                        &unknown_tool_message(&call.name, &toolbox.names()),
                    );
                };
                if expected_tool
                    .as_ref()
                    .is_none_or(|expected| !Arc::ptr_eq(expected, &tool))
                {
                    return error_result(&call.id, "tool replaced before execution");
                }
                if let (Some(progress), Some(log)) = (
                    ctx.service::<crate::plugins::recovery::Progress>()
                        .filter(|_| model_call),
                    crate::agent::scoped(&ctx).service::<crate::seams::SessionSvc>(),
                ) {
                    if let Some(receipt) = progress.reuse(&log, &tool, &call, &working_dir) {
                        // A gate repaired the arguments into a completed mutation.
                        // Fail closed here; outer result hooks must not observe a
                        // fabricated second successful execution.
                        let message = if wrapper.as_ref().is_some_and(|w| w.applies(&tool)) {
                            "already executed; current tool policy cannot verify the saved result"
                                .to_owned()
                        } else {
                            format!(
                                "already completed during this turn; do not execute again. {}",
                                receipt.content
                            )
                        };
                        return error_result(&call.id, &message);
                    }
                }
                // The agent's own token, not a fresh one: a long-running tool
                // that polls `ctx.cancel` has to actually see a stop, or a
                // cancel only takes effect after it finishes.
                //
                // Progress and questions reach the person through whoever drives
                // this agent, if anyone does.
                let session = crate::agent::scoped(&ctx).service::<crate::seams::SessionSvc>();
                let (progress, requester) =
                    match (ctx.service::<crate::seams::ToolDriverSvc>(), &session) {
                        (Some(driver), Some(log)) => (
                            driver.progress(log.id(), &call.id),
                            driver.requester(log.id()),
                        ),
                        _ => (ProgressSink::noop(), None),
                    };
                if !dispatch_is_current(&ctx, &wrapper) {
                    return error_result(&call.id, "tool policy replaced after preparation");
                }
                let tool_ctx = ToolContext {
                    working_dir: working_dir.clone(),
                    cancel: cancel.child_token(),
                    progress: progress.for_call(&call.id),
                    requester,
                };
                if let Some(reason) = explicit_review {
                    if let Err(message) = confirm_explicit_call(&call, &tool_ctx, &reason).await {
                        return error_result(&call.id, message);
                    }
                }
                // The one moment "this call is running" becomes true: every
                // waterfall listener delegated, so no gate refused it and no
                // scheduler held it back. Committed here rather than derived
                // from the assistant message, which is a fact about what the
                // model ASKED for and lands long before any of them decided.
                //
                // After the unknown-tool check above, so a tool nobody mounted
                // never announces a start it cannot have — the guard a driver
                // used to keep for itself.
                let body = async {
                    if !dispatch_is_current(&ctx, &wrapper) {
                        return error_result(&call.id, "tool policy replaced before execution");
                    }
                    if tool_ctx.cancel.is_cancelled()
                        || !toolbox
                            .get(&call.name)
                            .is_some_and(|live| std::sync::Arc::ptr_eq(&live, &tool))
                    {
                        return error_result(
                            &call.id,
                            "tool cancelled or replaced before execution",
                        );
                    }
                    if let Some(session) = session.filter(|_| model_call) {
                        crate::session::commit(
                            &ctx,
                            &session,
                            crate::session::SessionEvent::ToolStarted {
                                turn: exec_turn,
                                round: exec_round,
                                call: call.clone(),
                            },
                        );
                    }
                    let run = tool.execute(&call.arguments, &tool_ctx);
                    let output_call = (!model_call && !wraps_result && wrapper.is_none())
                        .then(|| (call.id.clone(), ctx.clone()));
                    let mut result = LIVE_OUTPUT_CALL.scope(output_call, run).await;
                    // Tools mint their own id-less results; pairing is the caller's.
                    result.call_id = call.id.clone();
                    if !result.is_error {
                        *executed.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some((tool.clone(), call.clone(), working_dir.clone()));
                    }
                    result
                };
                if let (Some(wrapper), Some((preparation, expected, instance))) =
                    (wrapper.as_ref(), prepared.as_deref())
                {
                    if expected.id != call.id
                        || expected.name != call.name
                        || expected.arguments != call.arguments
                        || !std::sync::Arc::ptr_eq(instance, &tool)
                    {
                        return error_result(
                            &call.id,
                            "tool or arguments changed after policy preparation",
                        );
                    }
                    let answered = REVIEW
                        .try_with(|r| r.answered.load(std::sync::atomic::Ordering::Relaxed))
                        .unwrap_or(false);
                    wrapper
                        .dispatch(
                            &call,
                            &tool_ctx,
                            &tool,
                            preparation,
                            answered,
                            Box::pin(body),
                        )
                        .await
                } else if wrapper.as_ref().is_some_and(|w| w.applies(&tool)) {
                    error_result(&call.id, "tool policy changed after preparation")
                } else {
                    if let Some(instances) = &unwrapped {
                        let mut instances = instances.lock().unwrap_or_else(|e| e.into_inner());
                        if !instances
                            .iter()
                            .any(|other| std::sync::Arc::ptr_eq(other, &tool))
                        {
                            instances.push(tool.clone());
                        }
                    }
                    let result = body.await;
                    if wrapper.as_ref().is_some_and(|w| w.applies(&tool)) {
                        return error_result(
                            &call.id,
                            "tool policy changed during execution; result withheld",
                        );
                    }
                    result
                }
            }) as BoxFuture<'_, ToolResult>
        },
    );
    let result = match review {
        Some(review) => REVIEW.scope(review, execute).await,
        None => execute.await,
    };
    // Only the replacement owns the terminal event for this call.
    if edit.is_some_and(|e| e.get().is_some()) {
        return result;
    }
    let policy_now_applies = expected_dispatch
        .as_ref()
        .zip(unwrapped_at_release)
        .is_some_and(|(policy, instances)| {
            let instances =
                std::mem::take(&mut *instances.lock().unwrap_or_else(|e| e.into_inner()));
            instances.iter().any(|tool| policy.applies(tool))
        });
    let result = if policy_now_applies || !dispatch_is_current(agent_ctx, &expected_dispatch) {
        error_result(
            &original_id,
            "tool policy changed; result withheld, do not retry automatically",
        )
    } else {
        result
    };
    // The tool may already have performed the operation when a hook reports an
    // error or a policy withholds the output. Keep only the proof and account
    // for the result that can actually be logged.
    if let (Some(progress), Some(log), Some((tool, call, cwd))) = (
        recovery,
        session.as_ref(),
        proof.lock().unwrap_or_else(|e| e.into_inner()).take(),
    ) {
        progress.record(log, round, tool, call, cwd, &result);
    }
    if let Some(log) = session {
        crate::session::commit(
            agent_ctx,
            &log,
            crate::session::SessionEvent::ToolExecutionFinished {
                turn,
                round,
                call_id: result.call_id.clone(),
                is_error: result.is_error,
            },
        );
    }
    result
}

pub(crate) fn malformed_tool_name(name: &str) -> bool {
    // The model's own argument markup (GLM) that the serving side failed to
    // split off the name. No tool name can contain it.
    ["arg_value>", "arg_key>"]
        .iter()
        .any(|tag| name.contains(tag))
}

/// Suggestions describe only the live catalog. They never repair or dispatch a call.
fn unknown_tool_message(name: &str, available: &[String]) -> String {
    if malformed_tool_name(name) {
        return MALFORMED_TOOL_NAME.into();
    }
    let leaf = |name: &str| {
        name.rsplit("__")
            .next()
            .unwrap_or(name)
            .to_ascii_lowercase()
    };
    let requested = leaf(name);
    let mut candidates: Vec<_> = available
        .iter()
        .filter_map(|candidate| {
            nearby_tool_name(&requested, &leaf(candidate)).map(|distance| (distance, candidate))
        })
        .collect();
    candidates.sort_unstable();
    candidates.dedup_by(|a, b| a.1 == b.1);
    let suggestions: Vec<_> = candidates
        .into_iter()
        .take(3)
        .map(|(_, candidate)| format!("`{candidate}`"))
        .collect();
    if suggestions.is_empty() {
        format!("unknown tool `{name}`. Use a name from the available tool definitions.")
    } else {
        format!(
            "unknown tool `{name}`. Related available tools: {}. Check their definitions before calling again.",
            suggestions.join(", ")
        )
    }
}

/// A small edit-distance window handles typos without suggesting unrelated tools.
/// Bound both names so malformed model output cannot cause quadratic unbounded work.
fn nearby_tool_name(requested: &str, candidate: &str) -> Option<usize> {
    let requested: Vec<_> = requested.chars().take(129).collect();
    let candidate: Vec<_> = candidate.chars().take(129).collect();
    if requested.is_empty() || requested.len() > 128 || candidate.len() > 128 {
        return None;
    }
    let limit = if requested.len() < 4 { 1 } else { 2 };
    if requested.len().abs_diff(candidate.len()) > limit {
        return None;
    }
    let mut previous: Vec<_> = (0..=candidate.len()).collect();
    let mut current = vec![0; candidate.len() + 1];
    for (i, left) in requested.iter().enumerate() {
        current[0] = i + 1;
        for (j, right) in candidate.iter().enumerate() {
            current[j + 1] = (previous[j + 1] + 1)
                .min(current[j] + 1)
                .min(previous[j] + usize::from(left != right));
        }
        if current.iter().all(|&distance| distance > limit) {
            return None;
        }
        std::mem::swap(&mut previous, &mut current);
    }
    let distance = previous[candidate.len()];
    (distance <= limit).then_some(distance)
}

pub fn error_result(call_id: &str, message: &str) -> ToolResult {
    ToolResult {
        call_id: call_id.to_string(),
        content: message.to_string(),
        is_error: true,
        images: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::unknown_tool_message;

    #[tokio::test]
    async fn recovery_reuses_the_execution_copy_without_rewriting_model_history() {
        use super::*;
        use crate::plugins::recovery::Progress;
        use crate::seams::{SessionSvc, ToolBox};
        use crate::session::{SessionEvent, SessionLog};
        use atomcode_kernel::tool::ToolCall;
        use atomcode_plexus::App;

        struct Mutation;
        #[async_trait::async_trait]
        impl Tool for Mutation {
            fn name(&self) -> &str {
                "mutation"
            }
            fn description(&self) -> &str {
                "Test a typed flag"
            }
            fn parameters_schema(&self) -> serde_json::Value {
                serde_json::json!({"properties":{"write":{"type":"boolean"}}})
            }
            fn parallel_safe(&self, args: &str) -> bool {
                serde_json::from_str::<serde_json::Value>(args).unwrap()["write"] != true
            }
            async fn execute(&self, args: &str, _: &ToolContext) -> ToolResult {
                ToolResult {
                    call_id: String::new(),
                    content: args.into(),
                    is_error: false,
                    images: vec![],
                }
            }
        }

        let app = App::new(Default::default(), Default::default());
        let ctx = app.context();
        let tools = Arc::new(ToolBox::new());
        tools.register(Arc::new(Mutation)).unwrap();
        let _tools = ctx.provide::<ToolsSvc>(tools).unwrap();
        let log = Arc::new(SessionLog::new("typed-call"));
        let _log = ctx.provide::<SessionSvc>(log.clone()).unwrap();
        let progress = Arc::new(Progress::default());
        let _progress = ctx.provide::<Progress>(progress.clone()).unwrap();
        let turn = log.next_turn();
        progress.reset(log.id(), turn, false);
        let original = r#"{"write":"true"}"#;
        let effective = r#"{"write":true}"#;
        let make_exec = |id: &str, arguments: &str| ToolExec {
            call: ToolCall {
                id: id.into(),
                name: "mutation".into(),
                arguments: arguments.into(),
            },
            round: 0,
            turn,
            working_dir: Default::default(),
            authorization: Default::default(),
        };
        let exec = make_exec("first", original);
        log.record(SessionEvent::AssistantMessage {
            turn,
            round: 0,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: vec![exec.call.clone()],
            reasoning_blocks: vec![],
            meta: None,
        });
        let resolved = ResolvedCall::new(&ctx, exec);
        assert!(!resolved.parallel_safe());
        let result = resolved
            .run(&ctx, CancellationToken::new(), Default::default())
            .await;
        assert_eq!(result.content, effective);
        log.record(SessionEvent::ToolResultLogged {
            turn,
            round: 0,
            call_id: result.call_id,
            content: result.content,
            images: vec![],
            is_error: false,
        });
        assert!(progress.confirmed(&log));
        assert_eq!(progress.recover(&log, 1, true), Some(1));
        for args in [original, effective] {
            let retry = execute_one(
                &ctx,
                CancellationToken::new(),
                Default::default(),
                make_exec("retry", args),
            )
            .await;
            assert!(
                !retry.is_error && retry.content.contains("confirmed result reused"),
                "{}",
                retry.content
            );
        }
        let events = log.events();
        assert!(
            matches!(&events[0].event,SessionEvent::AssistantMessage{tool_calls,..} if tool_calls[0].arguments==original)
        );
        let started: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::ToolStarted { call, .. } => Some(call.arguments.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(started, [effective]);
    }

    #[test]
    fn tool_suggestions_are_bounded_and_stable_across_catalog_order() {
        let mut names: Vec<String> = [
            "mcp__gamma__read_file",
            "write_file",
            "mcp__delta__read_file",
            "mcp__beta__read_file",
            "mcp__alpha__read_file",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let message = unknown_tool_message("read_flie", &names);
        names.reverse();
        assert_eq!(message, unknown_tool_message("read_flie", &names));
        assert_eq!(
            names.iter().filter(|name| message.contains(*name)).count(),
            3
        );
        assert!(message.contains("mcp__alpha__read_file"));
        assert!(!message.contains("write_file"));
    }

    #[test]
    fn tool_suggestions_preserve_live_names_and_handle_malformed_names() {
        let names = vec!["read_file".to_string()];
        assert!(unknown_tool_message("READ_FILE", &names).contains("`read_file`"));
        // GLM's wire tags. The screen shows them as `</argValue>`: a tool name's
        // underscores are display-cased away (`display_tool_name`).
        for tag in ["</arg_value>", "</arg_key>", "<arg_value>", "<arg_key>"] {
            assert_eq!(
                unknown_tool_message(&format!("todowriteitr=1{tag}"), &names),
                super::MALFORMED_TOOL_NAME
            );
        }
        for requested in ["".to_string(), "读取文件".repeat(100), "build".to_string()] {
            let message = unknown_tool_message(&requested, &names);
            assert!(message.contains("unknown tool"));
            assert!(!message.contains("`read_file`"));
        }
    }
}
