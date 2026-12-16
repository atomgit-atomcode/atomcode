//! A line-delimited JSON-RPC front end on stdio.
//!
//! The point is not the protocol — it is that a front end with no terminal, no
//! human, and no rendering fills the same `ui` slot as the REPL and needs
//! nothing else to change. Everything it exposes it resolves from the tree:
//! agents from the registry, transcripts from the session log, live events from
//! the bus.
//!
//! One JSON object per line in, one per line out. stdout carries the protocol
//! and nothing else, which is why the `sdk` bundle silences the renderer.
//!
//! # The asking half of the protocol
//!
//! A client that drives an agent has to answer it, so this front end fills the
//! `user-questions` seam as well as `ui`:
//!
//! - `user/question` is sent with `{ id, question, options, asker, about }`.
//!   `options` is the question's `values()` — **plain strings** such as
//!   `allow`, `allow_always`, `allow_always_all`, `deny`; the labels beside
//!   them are for the eye and are not accepted back.
//! - `user/answer` must carry `{ id, answer }` with the **id it was sent with**
//!   and the option value **echoed verbatim**. A label, a `{value: …}` object,
//!   a missing `answer`, a string id or a word the question did not offer are
//!   all refused with a diagnostic error rather than read as a refusal: an
//!   answer that cannot be applied is not the person saying no.
//! - `user/question/expired` is pushed when a question runs out of time
//!   (`{ id, reason: "timeout", seconds }`), so a card that can no longer be
//!   answered can be greyed out instead of staying clickable forever.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use atomcode_plexus::{Context, Plugin};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::agent::AgentId;
use crate::events::SessionEventCommitted;
use crate::seams::{
    AgentLoopSvc, AgentsSvc, ControlSvc, UiSvc, UserInterface, UserQuestions, UserQuestionsSvc,
};
use crate::session::Committed;

// Keep diagnostics and pipelined work bounded even if the client never
// replies. Older expired IDs still report "closed".
const MAX_EXPIRED: usize = 256;
const MAX_QUEUED: usize = 128;

/// Asking, over the same socket.
///
/// A program driving an agent can approve things — it just needs to be asked in
/// a way it can answer. Without this the JSON-RPC front end had to fall back to
/// refusing every risky call, which makes it useless for exactly the automation
/// it exists to serve.
struct RpcQuestions {
    outgoing: mpsc::UnboundedSender<Value>,
    pending: Mutex<HashMap<u64, Pending>>,
    /// Questions that ran out of time. Kept so a late answer can be told apart
    /// from an id that was never issued: one says "you were too slow", the
    /// other says "you are answering something that does not exist".
    expired: Mutex<VecDeque<u64>>,
    disconnected: tokio_util::sync::CancellationToken,
    next_id: AtomicU64,
    timeout: std::time::Duration,
}

/// A question that is out and waiting.
struct Pending {
    tx: oneshot::Sender<crate::seams::AnswerOutcome>,
    /// The words this question offered. An answer that is not one of them is
    /// not consent, and is refused as malformed rather than delivered — the
    /// word a client invented must never decide anything.
    options: Vec<String>,
}

// A tool future can be dropped directly by cancellation. Do not leave its
// question in the map until a client happens to send a late answer.
struct PendingGuard<'a> {
    questions: &'a RpcQuestions,
    id: u64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.questions
            .pending
            .lock()
            .expect("questions poisoned")
            .remove(&self.id);
    }
}

impl RpcQuestions {
    fn new(outgoing: mpsc::UnboundedSender<Value>) -> Self {
        Self::with_timeout(outgoing, std::time::Duration::from_secs(300))
    }

    fn with_timeout(outgoing: mpsc::UnboundedSender<Value>, timeout: std::time::Duration) -> Self {
        Self {
            outgoing,
            pending: Mutex::new(HashMap::new()),
            expired: Mutex::new(VecDeque::new()),
            disconnected: Default::default(),
            next_id: AtomicU64::new(1),
            timeout,
        }
    }

    /// Hand an answer to the question waiting for it.
    ///
    /// Every way of not delivering comes back as an error that says which one
    /// it was, because the client that sent it is the only party that can act
    /// on it — the old `delivered: false` told nobody anything.
    fn deliver(&self, id: u64, answer: &str) -> Result<(), String> {
        let mut pending = self.pending.lock().expect("questions poisoned");
        let Some(entry) = pending.get(&id) else {
            let message = if self.expired.lock().expect("expired poisoned").contains(&id) {
                format!(
                    "question #{id} expired after {}s without an answer; the turn has moved on, so a late answer cannot be applied",
                    self.timeout.as_secs()
                )
            } else if id == 0 || id >= self.next_id.load(Ordering::SeqCst) {
                format!("no question #{id} was ever asked on this connection")
            } else {
                format!("question #{id} is already closed; nothing is waiting with that id")
            };
            tracing::warn!(id, answer, reason = %message, "user/answer could not be delivered");
            return Err(message);
        };
        if !entry.options.iter().any(|offered| offered == answer) {
            let offered = entry.options.join(" / ");
            let message = format!(
                "`{answer}` is not one of the values question #{id} offered ({offered}); echo the value verbatim"
            );
            // The pending entry stays: the question is still answerable, and a
            // malformed reply must not burn it.
            tracing::warn!(id, answer, offered = %offered, "user/answer was not an offered value");
            return Err(message);
        }
        let entry = pending.remove(&id).expect("just looked up");
        drop(pending);
        if entry
            .tx
            .send(crate::seams::AnswerOutcome::Answered(answer.to_string()))
            .is_err()
        {
            let message = format!(
                "question #{id} was closed before this answer arrived (the asking turn timed out or was cancelled)"
            );
            tracing::warn!(
                id,
                answer,
                "user/answer arrived after the asker stopped waiting"
            );
            return Err(message);
        }
        Ok(())
    }

    /// Forget a question and tell the client it can no longer be answered.
    fn expire(&self, id: u64) {
        // Use the same lock order as deliver so a late reply sees the reason.
        {
            let mut pending = self.pending.lock().expect("questions poisoned");
            pending.remove(&id);
            let mut expired = self.expired.lock().expect("expired poisoned");
            if expired.len() == MAX_EXPIRED {
                expired.pop_front();
            }
            expired.push_back(id);
        }
        let seconds = self.timeout.as_secs();
        let _ = self.outgoing.send(json!({
            "jsonrpc": "2.0",
            "method": "user/question/expired",
            "params": { "id": id, "reason": "timeout", "seconds": seconds },
        }));
        tracing::warn!(id, seconds, "user/question expired without an answer");
    }
}

#[async_trait]
impl UserQuestions for RpcQuestions {
    fn describe(&self) -> String {
        "the connected JSON-RPC client".into()
    }

    /// The exchange, keeping the reason there was no answer: this front end is
    /// the one that times out, so it is the one that knows a silence is not a
    /// refusal.
    async fn ask_outcome(&self, question: &crate::seams::Question) -> crate::seams::AnswerOutcome {
        use crate::seams::AnswerOutcome;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("questions poisoned").insert(
            id,
            Pending {
                tx,
                options: question.values(),
            },
        );
        let _guard = PendingGuard {
            questions: self,
            id,
        };
        let sent = self.outgoing.send(json!({
            "jsonrpc": "2.0",
            "method": "user/question",
            "params": {
                "id": id,
                "question": question.prompt,
                "options": question.values(),
                // The structured half, for a client that draws its own prompt.
                // A client that ignores it still has the sentence above.
                "asker": question.asker,
                "about": question.about.as_ref().map(|a| json!({
                    "tool": a.tool,
                    "arguments": a.arguments,
                    "grant": a.grant,
                })),
            },
        }));
        if sent.is_err() {
            tracing::warn!(
                id,
                "user/question could not be sent: no client is connected"
            );
            return AnswerOutcome::Undelivered("no client is connected to answer".into());
        }
        let cancel = crate::agent::current()
            .and_then(|ctx| {
                let log = ctx.service::<crate::seams::SessionSvc>()?;
                Some(
                    ctx.service::<AgentsSvc>()?
                        .by_session(log.id())?
                        .cancel_token(),
                )
            })
            .unwrap_or_default();
        let result = tokio::select! {
            biased;
            result = tokio::time::timeout(self.timeout, rx) => result,
            _ = self.disconnected.cancelled() => {
                    return AnswerOutcome::Undelivered("client disconnected".into());
            }
            _ = cancel.cancelled() => {
                    return AnswerOutcome::Undelivered("turn cancelled".into());
            }
        };
        match result {
            Ok(Ok(outcome)) => outcome,
            // The sender was dropped without an answer — the tree went away
            // under the question rather than the person declining it.
            Ok(Err(_)) => {
                AnswerOutcome::Undelivered("the question was dropped before an answer came".into())
            }
            Err(_) => {
                self.expire(id);
                AnswerOutcome::Expired
            }
        }
    }

    async fn ask(&self, question: &crate::seams::Question) -> Option<String> {
        self.ask_outcome(question).await.into_answer()
    }
}

struct JsonRpc {
    /// Built at apply time so the slot is filled while the tree mounts, and
    /// held here so `run` writes to the same channel the asker does.
    outgoing: mpsc::UnboundedSender<Value>,
    incoming: Mutex<Option<mpsc::UnboundedReceiver<Value>>>,
    questions: Arc<RpcQuestions>,
}

/// A request the client sent.
struct Call {
    id: Value,
    method: String,
    params: Value,
}

fn parse_call(line: &str) -> Result<Call, String> {
    let value: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .ok_or("missing `method`")?
        .to_string();
    Ok(Call {
        id: value.get("id").cloned().unwrap_or(Value::Null),
        method,
        params: value.get("params").cloned().unwrap_or(json!({})),
    })
}

#[async_trait]
impl UserInterface for JsonRpc {
    fn describe(&self) -> String {
        "line-delimited JSON-RPC on stdio".into()
    }

    async fn run(&self, ctx: &Context, initial: Option<String>) -> Result<(), String> {
        let driver = ctx.require::<AgentLoopSvc>().map_err(|e| e.to_string())?;
        let agents = ctx.require::<AgentsSvc>().map_err(|e| e.to_string())?;

        // Every committed session event is forwarded as a notification. The
        // client gets the same stream a UI renders from, because there is only
        // one stream.
        let out_tx = self.outgoing.clone();
        let mut out_rx = self
            .incoming
            .lock()
            .expect("jsonrpc receiver poisoned")
            .take()
            .ok_or("this front end can only be run once")?;
        let notify_tx = out_tx.clone();
        let stream = ctx.on_emit::<SessionEventCommitted>(move |committed: &Committed| {
            let _ = notify_tx.send(json!({
                "jsonrpc": "2.0",
                "method": "session/event",
                "params": {
                    "session": committed.session,
                    "seq": committed.seq,
                    "event": committed.event,
                },
            }));
        });

        let (stop, mut stopped) = oneshot::channel();
        let disconnected = self.questions.disconnected.clone();
        let writer = tokio::spawn(async move {
            let mut stdout = tokio::io::stdout();
            let mut draining = false;
            loop {
                let message = tokio::select! {
                    _ = &mut stopped, if !draining => {
                        out_rx.close();
                        draining = true;
                        continue;
                    }
                    value = out_rx.recv() => match value {
                        Some(value) => value,
                        None => break,
                    }
                };
                let mut line = message.to_string();
                line.push('\n');
                if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err()
                {
                    disconnected.cancel();
                    break;
                }
            }
        });

        // Keep exactly one drive future. Poll stdin alongside it, including
        // during the initial prompt, so the same pipe can answer its questions.
        let drive = |agent: Arc<crate::agent::Agent>, id: Option<Value>| {
            let driver = driver.clone();
            let out = out_tx.clone();
            async move {
                let result = outcome_json(&driver.drive(&agent).await, agent.id());
                let message = match id {
                    Some(id) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                    None => json!({"jsonrpc":"2.0","method":"turn/complete","params":result}),
                };
                let _ = out.send(message);
            }
        };
        let mut active = None;
        if let Some(text) = initial {
            let agent = agents
                .create(ctx, crate::agent::CreateAgent::root(ctx))
                .await?;
            agent.send(text);
            active = Some(Box::pin(drive(agent, None)));
        }

        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        let mut queued = VecDeque::new();
        let mut eof = false;
        loop {
            let call = if active.is_none() && !queued.is_empty() {
                queued.pop_front().unwrap()
            } else {
                let line = tokio::select! {
                    biased;
                    _ = async { active.as_mut().unwrap().await }, if active.is_some() => {
                        active = None;
                        continue;
                    }
                    line = lines.next_line(), if !eof => match line {
                        Ok(Some(line)) => line,
                        _ => {
                            eof = true;
                            self.questions.disconnected.cancel();
                            continue;
                        }
                    },
                    else => break,
                };
                if line.trim().is_empty() {
                    continue;
                }
                match parse_call(&line) {
                    Ok(call) => call,
                    Err(message) => {
                        let _ = out_tx.send(error_response(Value::Null, -32700, &message));
                        continue;
                    }
                }
            };
            // Preserve serial dispatch for pipelined work and configuration.
            // Control messages must be able to bypass that queue.
            if active.is_some() && !matches!(call.method.as_str(), "user/answer" | "agent/cancel") {
                if call.method == "shutdown" {
                    // End input now, but acknowledge shutdown only after work
                    // already accepted on this connection has replied.
                    eof = true;
                    self.questions.disconnected.cancel();
                    queued.push_back(call);
                } else if queued.len() >= MAX_QUEUED {
                    let _ = out_tx.send(error_response(call.id, -32000, "request queue full"));
                } else {
                    queued.push_back(call);
                }
                continue;
            }
            if call.method == "agent/send" {
                match self.resolve(ctx, &call.params).await {
                    Ok(agent) => {
                        if let Some(text) = call.params.get("text").and_then(Value::as_str) {
                            agent.send(text);
                            active = Some(Box::pin(drive(agent, Some(call.id))));
                        } else {
                            let _ = out_tx.send(error_response(call.id, -32000, "missing `text`"));
                        }
                    }
                    Err(message) => {
                        let _ = out_tx.send(error_response(call.id, -32000, &message));
                    }
                }
                continue;
            }
            match self.dispatch(ctx, &call).await {
                Ok(Some(result)) => {
                    let _ = out_tx.send(json!({
                        "jsonrpc": "2.0",
                        "id": call.id,
                        "result": result,
                    }));
                }
                // `shutdown` answers and then ends the session.
                Ok(None) => {
                    let _ = out_tx.send(json!({
                        "jsonrpc": "2.0",
                        "id": call.id,
                        "result": { "ok": true },
                    }));
                    break;
                }
                Err(message) => {
                    let _ = out_tx.send(error_response(call.id, -32000, &message));
                }
            }
        }
        // The UI and question service retain senders. Close the receiver
        // explicitly and drain accepted responses before joining the writer.
        self.questions.disconnected.cancel();
        stream.dispose();
        let _ = stop.send(());
        let _ = writer.await;
        Ok(())
    }
}

impl JsonRpc {
    /// `Ok(None)` means "answer, then stop".
    async fn dispatch(&self, ctx: &Context, call: &Call) -> Result<Option<Value>, String> {
        let agents = ctx.require::<AgentsSvc>().map_err(|e| e.to_string())?;
        match call.method.as_str() {
            "agent/create" => {
                let agent = agents
                    .create(ctx, crate::agent::CreateAgent::root(ctx))
                    .await?;
                Ok(Some(json!({ "agent": agent.id() })))
            }
            "agent/list" => Ok(Some(json!({
                "agents": agents
                    .list()
                    .iter()
                    .map(|a| json!({ "id": a.id(), "status": format!("{:?}", a.status()) }))
                    .collect::<Vec<_>>(),
            }))),
            "agent/inject" => {
                let agent = self.resolve(ctx, &call.params).await?;
                let text = call
                    .params
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or("missing `text`")?;
                agent.inject(text, crate::session::InjectionOrigin::Reminder);
                Ok(Some(json!({ "queued": true })))
            }
            "agent/cancel" => {
                let agent = self.resolve(ctx, &call.params).await?;
                agent.cancel();
                Ok(Some(json!({ "cancelled": true })))
            }
            "session/transcript" => {
                let log = self.resolve(ctx, &call.params).await?.session();
                Ok(Some(json!({
                    "messages": log
                        .derive_messages()
                        .iter()
                        .map(|m| json!({ "role": format!("{:?}", m.role), "text": m.text }))
                        .collect::<Vec<_>>(),
                })))
            }
            "session/events" => {
                let log = self.resolve(ctx, &call.params).await?.session();
                let after = call
                    .params
                    .get("after")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                Ok(Some(json!({
                    "events": log
                        .since(after)
                        .iter()
                        .map(|e| json!({ "seq": e.seq, "event": e.event }))
                        .collect::<Vec<_>>(),
                })))
            }
            // What is mounted. A client that can see the tree can reason about
            // what this harness can do without being told out of band.
            "harness/seams" => Ok(Some(json!({ "services": ctx.service_names() }))),
            "harness/rows" => {
                let control = ctx.require::<ControlSvc>().map_err(|e| e.to_string())?;
                Ok(Some(json!({
                    "rows": control
                        .rows()
                        .await
                        .into_iter()
                        .map(|(id, plugin, enabled)| json!({ "id": id, "plugin": plugin, "enabled": enabled }))
                        .collect::<Vec<_>>(),
                })))
            }
            // Reconfigure the running tree. The client sends a patch layer as
            // TOML and gets back what moved; rows it did not touch keep running.
            "harness/patch" => {
                let control = ctx.require::<ControlSvc>().map_err(|e| e.to_string())?;
                let toml = call
                    .params
                    .get("patch")
                    .and_then(Value::as_str)
                    .ok_or("missing `patch` (a TOML layer)")?;
                Ok(Some(json!({ "result": control.patch(toml).await? })))
            }
            "harness/audit" => {
                let control = ctx.require::<ControlSvc>().map_err(|e| e.to_string())?;
                Ok(Some(json!({ "findings": control.audit().await })))
            }
            // The other half of `user/question`. Answers the client could not have
            // meant — a missing word, a label instead of a value, an id that is
            // not the number it was asked with — come back as an error saying
            // which, rather than as `delivered: false` and then a refusal.
            "user/answer" => Ok(Some(apply_answer(&self.questions, &call.params)?)),
            "shutdown" => Ok(None),
            other => Err(format!("unknown method `{other}`")),
        }
    }

    async fn resolve(
        &self,
        ctx: &Context,
        params: &Value,
    ) -> Result<Arc<crate::agent::Agent>, String> {
        let agents = ctx.require::<AgentsSvc>().map_err(|e| e.to_string())?;
        match params.get("agent").and_then(Value::as_u64) {
            Some(id) => agents
                .get(id as AgentId)
                .ok_or_else(|| format!("no agent #{id}")),
            // No id: address the only one, or create the first. Convenient for
            // a single-agent client without making multi-agent ambiguous.
            None => match agents.list().as_slice() {
                [only] => Ok(only.clone()),
                [] => {
                    agents
                        .create(ctx, crate::agent::CreateAgent::root(ctx))
                        .await
                }
                _ => Err("several agents exist; name one with `agent`".into()),
            },
        }
    }
}

fn outcome_json(outcome: &crate::seams::TurnOutcome, agent: AgentId) -> Value {
    json!({
        "agent": agent,
        "turn": outcome.turn,
        "steps": outcome.steps,
        "tool_calls": outcome.tool_calls,
        "stop": format!("{:?}", outcome.stop),
        "text": outcome.text,
        "error": outcome.error,
    })
}

/// Apply a `user/answer` payload to the question waiting for it.
///
/// Split out from the dispatch arm because the wire contract is the half of the
/// exchange a client is most likely to get wrong, and this is the code that has
/// to say so instead of going quiet.
fn apply_answer(questions: &RpcQuestions, params: &Value) -> Result<Value, String> {
    let id = params
        .get("id")
        .ok_or("`user/answer` needs `id`: the number `user/question` carried")?
        .as_u64()
        .ok_or("`id` must be the number `user/question` carried, not a string or an object")?;
    let answer = match params.get("answer") {
        None | Some(Value::Null) => {
            return Err(format!(
                "`user/answer` needs `answer` for question #{id}: one of the values `user/question` offered, echoed verbatim"
            ))
        }
        Some(Value::String(word)) => word.as_str(),
        Some(other) => {
            return Err(format!(
                "`answer` for question #{id} must be one of the offered strings (`allow` / `allow_always` / `allow_always_all` / `deny`), got {other}"
            ))
        }
    };
    questions.deliver(id, answer)?;
    Ok(json!({ "delivered": true, "id": id }))
}

fn error_response(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

pub struct JsonRpcUiPlugin;

#[async_trait]
impl Plugin for JsonRpcUiPlugin {
    fn name(&self) -> &'static str {
        "ui-jsonrpc"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["agents", "agent-loop"]
    }
    fn uses(&self) -> &'static [&'static str] {
        &["ui", "control", "session-defaults"]
    }
    fn provides(&self) -> &'static [&'static str] {
        // A program on the other end can answer, so this row fills both.
        &["ui", "user-questions"]
    }
    fn description(&self) -> &'static str {
        "line-delimited JSON-RPC on stdio, for a program on the other end"
    }
    async fn apply(&self, ctx: &Context, _config: &Value) -> Result<(), String> {
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Value>();
        let questions = Arc::new(RpcQuestions::new(out_tx.clone()));
        let _ = ctx
            .provide::<UserQuestionsSvc>(questions.clone())
            .map_err(|e| e.to_string())?;
        let _ = ctx
            .provide::<UiSvc>(Arc::new(JsonRpc {
                outgoing: out_tx,
                incoming: Mutex::new(Some(out_rx)),
                questions,
            }))
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seams::{
        AnswerOutcome, Question, UserQuestions, ANSWER_ALLOW, ANSWER_ALWAYS, ANSWER_ALWAYS_ALL,
        ANSWER_DENY,
    };
    use std::time::Duration;

    /// The card a risky `bash` call draws: every approval value plus the refusal,
    /// which is the vocabulary a client has to echo verbatim.
    fn approval() -> Question {
        Question::approval(
            "bash",
            r#"{"command": "rm -rf build"}"#,
            Some("rm -rf build"),
            None,
            Some("bash"),
        )
    }

    fn questions(timeout: Duration) -> (Arc<RpcQuestions>, mpsc::UnboundedReceiver<Value>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Arc::new(RpcQuestions::with_timeout(tx, timeout)), rx)
    }

    /// Ask in the background and return the id the client was given.
    async fn asked(
        questions: &Arc<RpcQuestions>,
        out: &mut mpsc::UnboundedReceiver<Value>,
    ) -> (u64, tokio::task::JoinHandle<AnswerOutcome>) {
        let asker = questions.clone();
        let handle = tokio::spawn(async move { asker.ask_outcome(&approval()).await });
        let sent = out.recv().await.expect("user/question");
        assert_eq!(sent["method"], "user/question");
        let id = sent["params"]["id"].as_u64().expect("a numeric id");
        assert_eq!(
            sent["params"]["options"],
            json!([ANSWER_ALLOW, ANSWER_ALWAYS, ANSWER_ALWAYS_ALL, ANSWER_DENY])
        );
        (id, handle)
    }

    /// Keeps what was logged, so a test can check that a failure was *told* and
    /// not merely returned.
    struct Capture {
        lines: Arc<Mutex<Vec<String>>>,
        inner: tracing::subscriber::NoSubscriber,
    }

    struct Line(String);

    impl tracing::field::Visit for Line {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push_str(&format!(" {}={:?}", field.name(), value));
        }
    }

    impl tracing::Subscriber for Capture {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }
        fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::Subscriber::new_span(&self.inner, span)
        }
        fn record(&self, id: &tracing::span::Id, values: &tracing::span::Record<'_>) {
            tracing::Subscriber::record(&self.inner, id, values)
        }
        fn record_follows_from(&self, id: &tracing::span::Id, follows: &tracing::span::Id) {
            tracing::Subscriber::record_follows_from(&self.inner, id, follows)
        }
        fn event(&self, event: &tracing::Event<'_>) {
            let mut line = Line(String::new());
            event.record(&mut line);
            self.lines.lock().expect("lines poisoned").push(format!(
                "{} {}",
                event.metadata().level(),
                line.0
            ));
        }
        fn enter(&self, id: &tracing::span::Id) {
            tracing::Subscriber::enter(&self.inner, id)
        }
        fn exit(&self, id: &tracing::span::Id) {
            tracing::Subscriber::exit(&self.inner, id)
        }
    }

    fn capturing<T>(body: impl FnOnce() -> T) -> (T, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let subscriber = Capture {
            lines: lines.clone(),
            inner: tracing::subscriber::NoSubscriber::default(),
        };
        (tracing::subscriber::with_default(subscriber, body), lines)
    }

    #[test]
    fn an_answer_to_a_question_nothing_asked_is_refused_and_warned_about() {
        let (tx, _out) = mpsc::unbounded_channel();
        let questions = RpcQuestions::new(tx);
        let (error, lines) = capturing(|| {
            apply_answer(&questions, &json!({ "id": 42, "answer": ANSWER_ALLOW }))
                .expect_err("no question #42 was ever asked")
        });
        assert!(error.contains("no question #42 was ever asked"), "{error}");
        let logged = lines.lock().expect("lines poisoned").join("\n");
        assert!(
            logged.contains("user/answer could not be delivered"),
            "the refusal has to be visible in the log too: {logged}"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_question_that_times_out_is_closed_and_the_client_is_told() {
        let (questions, mut out) = questions(Duration::from_secs(30));
        let (id, asker) = asked(&questions, &mut out).await;

        let outcome = asker.await.expect("the asking task");
        assert_eq!(outcome, AnswerOutcome::Expired);
        assert!(
            questions
                .pending
                .lock()
                .expect("pending poisoned")
                .is_empty(),
            "a question nobody can answer any more is not kept waiting"
        );

        let expired = out.recv().await.expect("user/question/expired");
        assert_eq!(expired["method"], "user/question/expired");
        assert_eq!(expired["params"]["id"], json!(id));
        assert_eq!(expired["params"]["reason"], json!("timeout"));

        // A decision the front end sends after that is told why it is too late,
        // rather than looking like a refusal the person made.
        let error = apply_answer(&questions, &json!({ "id": id, "answer": ANSWER_ALLOW }))
            .expect_err("the question has expired");
        assert!(error.contains("expired"), "{error}");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_answer_no_client_could_have_meant_is_refused_not_read_as_a_refusal() {
        let (questions, mut out) = questions(Duration::from_secs(30));
        let (id, asker) = asked(&questions, &mut out).await;

        for (params, expected) in [
            (json!({ "id": id }), "needs `answer`"),
            (
                json!({ "id": id, "answer": { "value": ANSWER_ALLOW } }),
                "must be one of the offered strings",
            ),
            (
                json!({ "id": id.to_string(), "answer": ANSWER_ALLOW }),
                "must be the number",
            ),
            (
                json!({ "id": id, "answer": "deny_all" }),
                "not one of the values",
            ),
        ] {
            let error = apply_answer(&questions, &params).expect_err("not deliverable");
            assert!(error.contains(expected), "{params}: {error}");
        }
        assert!(
            questions
                .pending
                .lock()
                .expect("pending poisoned")
                .contains_key(&id),
            "a malformed reply must not close the question it got wrong"
        );

        // The right word still lands, and it is what the asker receives.
        let delivered = apply_answer(&questions, &json!({ "id": id, "answer": ANSWER_ALLOW }))
            .expect("the offered value is delivered");
        assert_eq!(delivered["delivered"], json!(true));
        assert_eq!(
            asker.await.expect("the asking task"),
            AnswerOutcome::Answered(ANSWER_ALLOW.into())
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_refusal_still_reaches_the_asker_as_the_word_the_client_sent() {
        let (questions, mut out) = questions(Duration::from_secs(30));
        let (id, asker) = asked(&questions, &mut out).await;
        apply_answer(&questions, &json!({ "id": id, "answer": ANSWER_DENY }))
            .expect("deny is one of the offered values");
        assert_eq!(
            asker.await.expect("the asking task"),
            AnswerOutcome::Answered(ANSWER_DENY.into())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn ordinary_questions_preserve_timeout_and_disconnect() {
        use crate::seams::QuestionReply;
        let (questions, out) = questions(Duration::from_secs(1));
        let mut question = approval();
        question.about = None;
        assert!(matches!(
            questions.ask_reply(&question, None).await,
            QuestionReply::Expired
        ));
        drop(out);
        assert!(matches!(
            questions.ask_reply(&question, None).await,
            QuestionReply::Undelivered(_)
        ));
    }

    #[tokio::test]
    async fn dropped_asker_closes_its_question() {
        let (questions, mut out) = questions(Duration::from_secs(30));
        let (id, asker) = asked(&questions, &mut out).await;
        asker.abort();
        assert!(asker.await.unwrap_err().is_cancelled());
        assert!(!questions.pending.lock().unwrap().contains_key(&id));
    }

    #[test]
    fn expired_history_evicts_oldest_ids() {
        let (questions, _out) = questions(Duration::from_secs(1));
        for id in 1..=MAX_EXPIRED as u64 + 1 {
            questions.expire(id);
        }
        let expired = questions.expired.lock().unwrap();
        assert_eq!(expired.len(), MAX_EXPIRED);
        assert_eq!(expired.front(), Some(&2));
        assert_eq!(expired.back(), Some(&(MAX_EXPIRED as u64 + 1)));
    }
}
