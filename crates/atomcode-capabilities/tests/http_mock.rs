//! Deterministic provider tests against a LOCAL mock HTTP server (no network, no key).
//! Run by default in CI. Covers:
//!   - open-call retry (transient 500 → retry → succeed; persistent 500 → exhaust → Err)
//!   - multi-round turn-loop (round 1 tool call → kernel executes tool → round 2 final
//!     answer), with the general WireLogHooks observing each round.
#![cfg(feature = "provider")]

use async_trait::async_trait;
use atomcode_capabilities::hooks::WireLogHooks;
use atomcode_capabilities::provider::{OpenAiCompatConfig, OpenAiCompatProvider, RetryPolicy};
use atomcode_kernel::agent::{Agent, AutoRespond};
use atomcode_kernel::event::{AgentCommand, AgentEvent};
use atomcode_kernel::message::Message;
use atomcode_kernel::provider::{ChatOptions, LlmProvider};
use atomcode_kernel::stream::StreamEvent;
use atomcode_kernel::tool::{Tool, ToolContext, ToolRegistry, ToolResult};
use futures::StreamExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CHAT_PATH: &str = "/chat/completions";

/// Neutralizes the developer machine's ambient proxy for the duration of a test.
///
/// The provider installs an explicit proxy only when its system probe returns
/// one. When the probe returns nothing, reqwest falls back to its own
/// environment detection, so a machine with `HTTPS_PROXY` set sends a loopback
/// request to the proxy instead of the local gateway — and the proxy probe is
/// spent out of the open budget, which turns the expected TTFB timeout into a
/// non-retryable budget exhaustion. `nextest` runs one test per process, so
/// saving and restoring the variables here cannot leak into another test.
struct NoAmbientProxy(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl NoAmbientProxy {
    fn new() -> Self {
        const KEYS: [&str; 6] = [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ];
        let saved = KEYS
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect();
        for key in KEYS {
            std::env::remove_var(key);
        }
        Self(saved)
    }
}

impl Drop for NoAmbientProxy {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// A final-answer SSE response (text + stop + usage + [DONE]).
const FINAL_SSE: &str = "data: {\"id\":\"resp-final\",\"choices\":[{\"delta\":{\"content\":\"It is noon.\"}}]}\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":4}}\n\
data: [DONE]\n";

/// A tool-call SSE response (assembles one whole ToolCall + finish_reason=tool_calls).
const TOOL_CALL_SSE: &str = "data: {\"id\":\"resp-tool\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"get_time\",\"arguments\":\"{}\"}}]}}]}\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3}}\n\
data: [DONE]\n";

/// Round-1 SSE from a THINKING model: reasoning_content deltas FOLLOWED by a tool call.
/// The kernel accumulates the reasoning onto the assistant message; whether it is
/// echoed back next round is the per-model ReasoningPolicy under test.
const ROUND1_REASONING_TOOL_SSE: &str = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Let me think. \"}}]}\n\
data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"I should call get_time.\"}}]}\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"get_time\",\"arguments\":\"{}\"}}]}}]}\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3}}\n\
data: [DONE]\n";

/// Build a provider pointed at the mock server, with FAST retry backoff so the
/// exhaustion test does not sleep for real seconds.
fn provider_for(server_uri: &str, model: &str) -> OpenAiCompatProvider {
    let mut cfg = OpenAiCompatConfig::new("test-key", server_uri, model);
    cfg.retry = RetryPolicy {
        max_attempts: 3,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(5),
    };
    OpenAiCompatProvider::new(cfg).expect("build provider")
}

// ---------------------------------------------------------------------------
// Retry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn retry_on_transient_500_then_succeeds() {
    let server = MockServer::start().await;
    // First request: 500 (transient). Mounted first + limited so it serves once.
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    // Subsequent: 200 with a real SSE body.
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(FINAL_SSE))
        .mount(&server)
        .await;

    let provider = provider_for(&server.uri(), "glm-test");
    let mut stream = provider
        .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
        .await
        .expect("open should succeed after one retry");

    let mut text = String::new();
    let mut done = false;
    while let Some(ev) = stream.next().await {
        match ev {
            StreamEvent::TextDelta(t) => text.push_str(&t),
            StreamEvent::Done { .. } => done = true,
            StreamEvent::Error(e) => panic!("unexpected stream error: {}", e.message),
            _ => {}
        }
    }
    assert!(done, "stream must complete");
    assert_eq!(text, "It is noon.");

    let reqs = server.received_requests().await.unwrap();
    assert_eq!(
        reqs.len(),
        2,
        "one 500 + one 200 = the retry actually happened"
    );
}

#[tokio::test]
async fn retry_exhausts_on_persistent_500_returns_err() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let provider = provider_for(&server.uri(), "glm-test"); // max_attempts = 3
    let res = provider
        .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
        .await;

    let err = res
        .err()
        .expect("persistent 500 must return Err on the open");
    assert!(err.retryable, "500 is classified retryable");
    assert!(
        err.message.contains("500"),
        "message should carry the status: {}",
        err.message
    );

    let reqs = server.received_requests().await.unwrap();
    assert_eq!(
        reqs.len(),
        3,
        "should try exactly max_attempts (3) times then give up"
    );
}

#[tokio::test]
async fn open_failure_parses_provider_error_code_and_reason() {
    let server = MockServer::start().await;
    let body = serde_json::json!({
        "error": {
            "message": "The model `x` does not exist",
            "type": "invalid_request_error",
            "code": "model_not_found"
        }
    })
    .to_string();
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(400).set_body_string(body))
        .mount(&server)
        .await;

    let provider = provider_for(&server.uri(), "glm-test");
    let err = provider
        .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
        .await
        .err()
        .expect("a 400 must surface an Err");

    assert!(!err.retryable, "400 is fatal");
    // In the message string: status + type + code + reason.
    assert!(err.message.contains("400"), "status: {}", err.message);
    assert!(
        err.message.contains("invalid_request_error"),
        "type: {}",
        err.message
    );
    assert!(
        err.message.contains("model_not_found"),
        "code: {}",
        err.message
    );
    assert!(
        err.message.contains("does not exist"),
        "reason: {}",
        err.message
    );
    // STRUCTURED fields (not just the message string):
    assert_eq!(err.http_status, Some(400), "structured HTTP status");
    assert_eq!(
        err.code.as_deref(),
        Some("model_not_found"),
        "structured provider code"
    );
}

#[tokio::test]
async fn a_400_with_no_body_is_marked_for_the_caller_to_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;

    let err = provider_for(&server.uri(), "glm-test")
        .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
        .await
        .err()
        .expect("a 400 must surface an Err");

    // A rejected request says why; a bare 400 is a gateway that did not.
    assert!(err.retryable, "a 400 with no body may be resent");
    assert_eq!(err.http_status, Some(400));
    assert_eq!(
        err.code.as_deref(),
        Some(atomcode_kernel::stream::EMPTY_BAD_REQUEST_CODE)
    );
    assert!(
        !err.is_context_overflow(),
        "the harness decides that on a repeat"
    );
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1,
        "the provider leaves the resend to its caller"
    );
}

#[tokio::test]
async fn the_kernel_loop_resends_a_bare_400_only_once() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;

    let outcome = Agent::builder()
        .provider(Arc::new(provider_for(&server.uri(), "glm-test")))
        .tools(ToolRegistry::new().mount(&[]))
        .max_rounds(3)
        .build()
        .run_to_completion("hi", AutoRespond::AllowAll)
        .await;

    assert!(outcome.error.is_some(), "the turn should fail");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn agent_outcome_carries_structured_error_code() {
    let server = MockServer::start().await;
    let body = serde_json::json!({
        "error": { "message": "nope", "type": "invalid_request_error", "code": "model_not_found" }
    })
    .to_string();
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(400).set_body_string(body))
        .mount(&server)
        .await;

    let provider = Arc::new(provider_for(&server.uri(), "glm-test"));
    let tools = ToolRegistry::new().mount(&[]);
    let outcome = Agent::builder()
        .provider(provider)
        .tools(tools)
        .max_rounds(3)
        .build()
        .run_to_completion("hi", AutoRespond::AllowAll)
        .await;

    // The structured code threads all the way out: adapter → ProviderError →
    // AgentEvent::Error → Outcome.
    assert!(outcome.error.is_some(), "the turn should fail");
    assert_eq!(
        outcome.http_status,
        Some(400),
        "Outcome carries structured HTTP status"
    );
    assert_eq!(
        outcome.error_code.as_deref(),
        Some("model_not_found"),
        "Outcome carries provider code"
    );
}

#[tokio::test]
async fn auth_4xx_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(401).set_body_string("bad key"))
        .mount(&server)
        .await;

    let provider = provider_for(&server.uri(), "glm-test");
    let err = provider
        .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
        .await
        .err()
        .expect("401 must error");
    assert!(!err.retryable, "401 must be fatal, not retryable");

    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1, "a fatal 401 must NOT be retried");
}

// ---------------------------------------------------------------------------
// Multi-round turn-loop
// ---------------------------------------------------------------------------

struct GetTimeTool;

#[async_trait]
impl Tool for GetTimeTool {
    fn name(&self) -> &str {
        "get_time"
    }
    fn description(&self) -> &str {
        "Get the current time."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    async fn execute(&self, _args: &str, _ctx: &ToolContext) -> ToolResult {
        // call_id left empty: the kernel fills it from the originating tool_call.
        ToolResult {
            call_id: String::new(),
            content: "12:00".into(),
            is_error: false,
            images: vec![],
        }
    }
}

#[tokio::test]
async fn multi_round_tool_loop_executes_tool_and_logs_each_round() {
    let server = MockServer::start().await;
    // Round 1: the model calls get_time (mounted first + limited → serves once).
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(TOOL_CALL_SSE))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    // Round 2+: the model gives the final answer.
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(FINAL_SSE))
        .mount(&server)
        .await;

    let provider = Arc::new(provider_for(&server.uri(), "glm-test"));

    // Capture the general wire-log hook's output to assert it fired per round.
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let log_sink = log.clone();
    let hooks = WireLogHooks::with_sink(Arc::new(move |s: &str| {
        log_sink.lock().unwrap().push(s.to_string())
    }));

    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(GetTimeTool));
    let tools = registry.mount(&["get_time"]);

    let outcome = Agent::builder()
        .provider(provider)
        .session_id("sess-test")
        .tools(tools)
        .hook(Arc::new(hooks))
        .max_rounds(5)
        .build()
        .run_to_completion("what time is it?", AutoRespond::AllowAll)
        .await;

    assert!(
        outcome.error.is_none(),
        "no error expected: {:?}",
        outcome.error
    );
    assert_eq!(
        outcome.text, "It is noon.",
        "final answer comes from round 2"
    );

    // The server saw exactly two LLM rounds.
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2, "expected 2 rounds: tool call + final answer");

    // Round 2's request must carry BOTH the assistant tool_call and the tool result.
    let round2 = String::from_utf8_lossy(&reqs[1].body);
    assert!(
        round2.contains("get_time"),
        "round 2 must echo the assistant tool_call"
    );
    assert!(
        round2.contains("12:00"),
        "round 2 must carry the tool result fed back by the kernel"
    );
    assert!(
        round2.contains("\"role\":\"tool\""),
        "round 2 must include a tool-role result message"
    );

    // The general WireLogHooks logged a request for EACH round (round 1 and round 2).
    let logs = log.lock().unwrap();
    let request_lines: Vec<&String> = logs
        .iter()
        .filter(|l| l.contains("[wire] request"))
        .collect();
    assert_eq!(
        request_lines.len(),
        2,
        "WireLogHooks must observe both rounds: {logs:?}"
    );

    // IDs threaded through the real loop: injected session_id present; both rounds share
    // ONE turn_id (same user message); request_id bumps per round.
    let joined = logs.join("\n");
    assert!(
        joined.contains("sess-test"),
        "injected session_id must appear in the log"
    );
    assert!(
        request_lines.iter().all(|l| l.contains("turn=1")),
        "both rounds share turn_id=1"
    );
    assert!(
        joined.contains("req=1") && joined.contains("req=2"),
        "request_id must bump per round"
    );
    // The PROVIDER's response id is captured onto Message.meta and shows in the response log.
    assert!(
        joined.contains("provider_response_id"),
        "provider response id must be recorded"
    );
    assert!(
        joined.contains("resp-final"),
        "round-2 response carries the provider's id: {joined}"
    );
    // Message.meta now also carries session_id + finish_reason (the response's "code").
    assert!(
        joined.contains("\"finish_reason\": \"tool_calls\""),
        "round-1 meta finish_reason: {joined}"
    );
    assert!(
        joined.contains("\"finish_reason\": \"stop\""),
        "round-2 meta finish_reason"
    );
    assert!(
        joined.contains("\"session_id\": \"sess-test\""),
        "meta carries session_id"
    );
}

// ---------------------------------------------------------------------------
// Multi-round REASONING round-trip (the load-bearing thinking-model behavior)
// ---------------------------------------------------------------------------

/// Drive a 2-round tool loop for `model`: round 1 emits `round1_sse`, round 2 the final
/// answer. Returns the requests the server received (so a test can inspect round 2's
/// body). Asserts the loop completed cleanly with the final answer.
async fn run_two_round(model: &str, round1_sse: &str) -> Vec<wiremock::Request> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(round1_sse.to_string()))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(FINAL_SSE))
        .mount(&server)
        .await;

    let provider = Arc::new(provider_for(&server.uri(), model));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(GetTimeTool));
    let tools = registry.mount(&["get_time"]);

    let outcome = Agent::builder()
        .provider(provider)
        .tools(tools)
        .max_rounds(5)
        .build()
        .run_to_completion("what time is it?", AutoRespond::AllowAll)
        .await;

    assert!(outcome.error.is_none(), "no error: {:?}", outcome.error);
    assert_eq!(outcome.text, "It is noon.", "final answer from round 2");
    server.received_requests().await.unwrap()
}

/// DeepSeek-V4 (Include): the round-1 reasoning the model returned is STORED by the
/// kernel and ECHOED BACK as `reasoning_content` on the assistant tool-call message in
/// round 2 — the round-trip DeepSeek-V4 REQUIRES (HTTP 400 "must be passed back" else).
#[tokio::test]
async fn multi_round_reasoning_is_echoed_back_for_deepseek_v4() {
    let reqs = run_two_round("deepseek-v4-flash", ROUND1_REASONING_TOOL_SSE).await;
    assert_eq!(reqs.len(), 2, "two rounds");

    let round2 = String::from_utf8_lossy(&reqs[1].body);
    assert!(
        round2.contains("reasoning_content"),
        "V4 (Include) must echo reasoning_content back in round 2"
    );
    assert!(
        round2.contains("I should call get_time."),
        "round 2 must echo the EXACT round-1 reasoning the kernel stored: {round2}"
    );
}

async fn drain_until_turn_complete(events: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>) {
    while let Some(ev) = events.recv().await {
        if matches!(ev, AgentEvent::TurnComplete { .. }) {
            return;
        }
    }
}

/// `round` is WITHIN a turn (resets each turn); `request_id` is SESSION-GLOBAL
/// (monotonic, never resets). They coincide only during the first turn. Drives TWO
/// turns on one long-lived session: turn 1 makes a tool call (2 rounds), turn 2 answers
/// directly (1 round). Asserts round resets to 1 in turn 2 while request_id keeps
/// climbing to 3 and turn_id increments to 2.
#[tokio::test]
async fn round_resets_per_turn_request_id_is_session_global() {
    let server = MockServer::start().await;
    // Request #1 → a tool call (drives turn 1 to a 2nd round); requests #2,#3 → final.
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(TOOL_CALL_SSE))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(FINAL_SSE))
        .mount(&server)
        .await;

    let provider = Arc::new(provider_for(&server.uri(), "glm-test"));
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = log.clone();
    let hooks = WireLogHooks::with_sink(Arc::new(move |s: &str| {
        sink.lock().unwrap().push(s.to_string())
    }));

    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(GetTimeTool));
    let tools = registry.mount(&["get_time"]);

    let mut handle = Agent::builder()
        .provider(provider)
        .session_id("sess-multiturn")
        .tools(tools)
        .hook(Arc::new(hooks))
        .max_rounds(5)
        .build()
        .spawn();

    // Turn 1 (tool call → 2 rounds), then Turn 2 (direct answer → 1 round).
    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "turn one".into(),
            images: vec![],
        })
        .unwrap();
    drain_until_turn_complete(&mut handle.events).await;
    handle
        .commands
        .send(AgentCommand::SendMessage {
            text: "turn two".into(),
            images: vec![],
        })
        .unwrap();
    drain_until_turn_complete(&mut handle.events).await;
    handle.commands.send(AgentCommand::Shutdown).unwrap();

    let logs = log.lock().unwrap();
    let reqs: Vec<&String> = logs
        .iter()
        .filter(|l| l.contains("[wire] request"))
        .collect();
    assert_eq!(
        reqs.len(),
        3,
        "turn1 (tool→2 rounds) + turn2 (1 round) = 3 requests: {reqs:?}"
    );
    assert!(reqs[0].contains("turn=1 round=1 req=1"), "got: {}", reqs[0]);
    assert!(reqs[1].contains("turn=1 round=2 req=2"), "got: {}", reqs[1]);
    // THE point: turn 2 RESETS round to 1, but request_id CONTINUES to 3 (and turn_id→2).
    assert!(
        reqs[2].contains("turn=2 round=1 req=3"),
        "round must reset while request_id is session-global: {}",
        reqs[2]
    );
}

/// DeepSeek-R1 (Exclude): even though the model returned reasoning in round 1 (and the
/// kernel stored it), it must NOT be echoed back in round 2 — R1 returns HTTP 400 if
/// `reasoning_content` is sent. Proves the kernel STORES but the L1 policy decides the
/// wire echo (mechanism vs policy).
#[tokio::test]
async fn multi_round_reasoning_is_stripped_for_deepseek_r1() {
    let reqs = run_two_round("deepseek-r1", ROUND1_REASONING_TOOL_SSE).await;
    assert_eq!(reqs.len(), 2, "two rounds");

    let round2 = String::from_utf8_lossy(&reqs[1].body);
    assert!(
        !round2.contains("reasoning_content"),
        "R1 (Exclude) must NOT echo reasoning_content (400 otherwise): {round2}"
    );
    // sanity: the round still carried the tool result + the assistant tool_call.
    assert!(round2.contains("12:00"), "tool result still fed back");
    assert!(
        round2.contains("get_time"),
        "assistant tool_call still echoed"
    );
}

// ---------------------------------------------------------------------------
// Transport failure: the connection is closed before the response completes
// (hyper `IncompleteMessage`).
//
// wiremock cannot model "accept the connection, then close it without responding",
// so this group hand-rolls a fake gateway on a raw `TcpListener`.
// ---------------------------------------------------------------------------

/// A controllable fake gateway: the first `fail_times` connections read the request
/// and then close outright (reproducing `connection closed before message completed`);
/// later connections answer with `sse`. Returns (base_url, connection counter).
fn flaky_gateway(
    fail_times: usize,
    sse: &'static str,
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = [0u8; 8192];
            let _ = s.read(&mut buf);
            let n = hits_bg.fetch_add(1, Ordering::SeqCst);
            if n < fail_times {
                drop(s); // no response at all — just close
                continue;
            }
            let body = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = s.write_all(body.as_bytes());
            let _ = s.flush();
        }
    });
    (format!("http://{addr}"), hits)
}

const SSE_HELLO: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
    "data: [DONE]\n\n"
);

#[tokio::test]
async fn incomplete_message_open_failure_is_retried_and_recovers() {
    let (base, hits) = flaky_gateway(2, SSE_HELLO);
    let provider = provider_for(&base, "test-model");
    let msgs = vec![Message::user("hi")];

    let stream = provider
        .chat_stream(&msgs, &[], &ChatOptions::default())
        .await
        .expect("after two closed connections the third must succeed");
    drop(stream);

    // 1 initial + 2 retries = 3 real connections.
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 3);
}

/// Pins the REPLAY semantics honestly: the server reads the WHOLE request body and
/// only then drops the connection — the client still replays it. This does NOT assert
/// that replaying is safe; it records that the server may well have received and
/// processed the first copy, and the retry hands it a second one.
#[tokio::test]
async fn retry_replays_the_request_even_when_server_read_it_fully() {
    let (base, hits) = flaky_gateway(1, SSE_HELLO);
    let provider = provider_for(&base, "test-model");
    let msgs = vec![Message::user("hi")];
    let _ = provider
        .chat_stream(&msgs, &[], &ChatOptions::default())
        .await;
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "server read the request then dropped → the client replayed it once"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_oversized_stream_line_terminates_without_reopening_the_request() {
    use atomcode_capabilities::provider::{
        AnthropicConfig, AnthropicProvider, OllamaConfig, OllamaProvider, ResponsesProvider,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    for (wire, code) in [
        ("anthropic", "sse_line_too_large"),
        ("ollama", "ndjson_line_too_large"),
        ("responses", "sse_line_too_large"),
    ] {
        // The large TCP transfer needs real socket readiness. An idle
        // current-thread runtime can otherwise advance the paused watchdog
        // before the next socket wakeup, even though the server is writing.
        tokio::time::resume();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let gateway = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 8192];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            let line = vec![b'x'; 16 * 1024 * 1024 + 1];
            // 声明多一个字节，关闭连接时客户端会收到传输错误。
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
                line.len() + 1
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            socket.write_all(&line).await.unwrap();
            (listener, socket)
        });
        let provider: Box<dyn LlmProvider> = match wire {
            "anthropic" => Box::new(
                AnthropicProvider::new(AnthropicConfig::new("test-key", &base, "test-model"))
                    .unwrap(),
            ),
            "ollama" => {
                Box::new(OllamaProvider::new(OllamaConfig::new(&base, "test-model")).unwrap())
            }
            _ => Box::new(
                ResponsesProvider::new(OpenAiCompatConfig::new("test-key", &base, "test-model"))
                    .unwrap(),
            ),
        };
        let mut stream = provider
            .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
            .await
            .unwrap();
        let event = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .expect("the local gateway should deliver the oversized line");
        assert!(
            matches!(&event, Some(StreamEvent::Error(error))
                if !error.retryable && error.code.as_deref() == Some(code)),
            "{wire} must report a terminal line limit error, got {event:?}"
        );
        let (listener, mut connection) = gateway.await.unwrap();
        connection.shutdown().await.unwrap();
        // Any erroneous reconnect or retry after the terminal event can
        // advance virtual time and fail the assertion without a wall-clock wait.
        tokio::time::pause();
        tokio::select! {
            biased;
            _ = listener.accept() => panic!("{wire} reopened after a terminal error"),
            next = stream.next() => assert!(next.is_none(), "{wire} yielded {next:?}"),
        }
    }
}

/// Accepts the connection but never responds and never closes — an upstream that
/// hangs with no first byte.
fn black_hole_gateway() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            if let Ok(s) = stream {
                held.push(s); // hold it open, never read, never write
            }
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn open_gives_up_on_a_hung_gateway_within_the_open_timeout() {
    // The budget this test measures is the open budget: a live system proxy
    // would spend part of it on its own probe and change which error surfaces.
    let _no_ambient_proxy = NoAmbientProxy::new();
    let base = black_hole_gateway();
    let mut cfg = OpenAiCompatConfig::new("k", &base, "test-model");
    // The open budget is `2 × open_timeout`, and the system-proxy probe (bounded
    // by its own 2 s deadline) is spent from that budget on every attempt. With a
    // tight `open_timeout` a slow probe turns the expected TTFB timeout into a
    // budget exhaustion, which reports `retryable: false` — the machine's probe
    // latency, not the timeout contract. Keep the budget strictly larger than
    // probe + timeout so this judge measures the contract.
    cfg.open_timeout = Duration::from_millis(2500);
    cfg.retry = RetryPolicy::none(); // single attempt, so the timing is unambiguous
    let provider = OpenAiCompatProvider::new(cfg).unwrap();
    let msgs = vec![Message::user("hi")];

    let started = std::time::Instant::now();
    let err = provider
        .chat_stream(&msgs, &[], &ChatOptions::default())
        .await
        .err()
        .expect("a hung gateway must time out, not wait forever");
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(8),
        "took {elapsed:?} — not bounded by open_timeout"
    );
    assert!(
        err.retryable,
        "a TTFB timeout is transient, so it must be retryable"
    );
}

// ---------------------------------------------------------------------------
// PHASE-AWARE byte-idle watchdog: prefill (first byte) uses `first_token_timeout`,
// inter-token (after the first byte) uses `idle_timeout`. Modeled with a gateway
// that sends the SSE HEADERS immediately (so the OPEN succeeds) but controls the
// timing of the BODY bytes.
// ---------------------------------------------------------------------------

/// Accepts, replies with SSE headers at once, then sleeps `prefill_delay` before the
/// first body byte, writes `head`, sleeps `inter_delay`, writes `tail`, and closes.
fn timed_body_gateway(
    prefill_delay: Duration,
    head: &'static str,
    inter_delay: Duration,
    tail: &'static str,
) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = [0u8; 8192];
            let _ = s.read(&mut buf);
            // Headers only — the body stream (`bytes_stream()`) starts empty, so the
            // first `next()` the byte loop awaits is the FIRST BODY BYTE below.
            let _ = s.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            let _ = s.flush();
            std::thread::sleep(prefill_delay);
            let _ = s.write_all(head.as_bytes());
            let _ = s.flush();
            std::thread::sleep(inter_delay);
            let _ = s.write_all(tail.as_bytes());
            let _ = s.flush();
        }
    });
    format!("http://{addr}")
}

fn phased_provider(base: &str, idle: Duration, first_token: Duration) -> OpenAiCompatProvider {
    let mut cfg = OpenAiCompatConfig::new("k", base, "test-model");
    cfg.idle_timeout = idle;
    cfg.first_token_timeout = first_token;
    cfg.retry = RetryPolicy::none(); // single attempt → timing is unambiguous
    OpenAiCompatProvider::new(cfg).unwrap()
}

const SSE_HI: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
const SSE_DONE: &str = "data: [DONE]\n\n";

/// PREFILL: the first body byte is delayed LONGER than `idle_timeout` but shorter than
/// `first_token_timeout`. The phase-aware watchdog must use the first-token budget, so
/// the stream survives and delivers content. (With a single uniform `idle` budget this
/// would spuriously fire "stream idle timeout" during a slow prefill.)
#[tokio::test]
async fn prefill_first_byte_uses_first_token_budget_not_idle() {
    // idle 100ms, first-token 5s, first byte at ~400ms (> idle, < first-token).
    let base = timed_body_gateway(
        Duration::from_millis(400),
        SSE_HI,
        Duration::from_millis(0),
        SSE_DONE,
    );
    let provider = phased_provider(&base, Duration::from_millis(100), Duration::from_secs(5));
    let msgs = vec![Message::user("hi")];

    let stream = provider
        .chat_stream(&msgs, &[], &ChatOptions::default())
        .await
        .expect("open succeeds — headers arrive immediately");
    let events: Vec<StreamEvent> = stream.collect().await;

    let saw_content = events
        .iter()
        .any(|e| matches!(e, StreamEvent::TextDelta(t) if t.contains("hi")));
    let idle_err = events
        .iter()
        .any(|e| matches!(e, StreamEvent::Error(err) if err.message.contains("idle timeout")));
    assert!(
        saw_content && !idle_err,
        "a slow prefill within the first-token budget must NOT idle-timeout; got {events:?}"
    );
}

/// INTER-TOKEN: after the first body byte arrives, a subsequent gap LONGER than
/// `idle_timeout` (but shorter than `first_token_timeout`) must still fire the idle
/// watchdog — the large first-token budget applies only to the FIRST byte.
#[tokio::test]
async fn inter_token_gap_uses_idle_budget_not_first_token() {
    // idle 100ms, first-token 5s; first byte immediate, SECOND byte at ~400ms.
    let base = timed_body_gateway(
        Duration::from_millis(0),
        SSE_HI,
        Duration::from_millis(400),
        SSE_DONE,
    );
    let provider = phased_provider(&base, Duration::from_millis(100), Duration::from_secs(5));
    let msgs = vec![Message::user("hi")];

    let stream = provider
        .chat_stream(&msgs, &[], &ChatOptions::default())
        .await
        .expect("open succeeds");
    let events: Vec<StreamEvent> = stream.collect().await;

    let saw_content = events
        .iter()
        .any(|e| matches!(e, StreamEvent::TextDelta(t) if t.contains("hi")));
    let idle_err = events
        .iter()
        .any(|e| matches!(e, StreamEvent::Error(err) if err.message.contains("idle timeout")));
    assert!(
        saw_content && idle_err,
        "after the first byte, an inter-token gap past `idle` must idle-timeout even with \
         a large first-token budget; got {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::Error(error)
        if error.message.contains("(stream_idle)") && error.message.contains("limit 100ms"))),
        "the actual HTTP stall must expose its phase and configured limit: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// OOM guard: hostile tool_call index (issue #762)
// ---------------------------------------------------------------------------

/// END-TO-END (real HTTP → SSE decode → StreamEvent) regression for #762: a hostile
/// server sending `tool_calls[].index: 999_999_999` must NOT make the adapter pad its
/// per-index buffer up to ~1e9 slots (OOM). The out-of-range delta is dropped and a
/// legitimate index-0 call in the SAME stream still assembles and is emitted.
///
/// Before the `MAX_TOOL_CALLS` bound this test did not merely fail — the decoder
/// allocated ~a billion slots (`while tool_calls.len() <= idx { push }`) and the
/// process OOM'd/hung, which is exactly the reported bug.
#[tokio::test]
async fn hostile_tool_call_index_does_not_oom_and_legit_call_survives() {
    const HOSTILE_SSE: &str = "data: {\"id\":\"resp-evil\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":999999999,\"id\":\"evil\",\"function\":{\"name\":\"pwn\",\"arguments\":\"{}\"}}]}}]}\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_ok\",\"function\":{\"name\":\"get_time\",\"arguments\":\"{}\"}}]}}]}\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3}}\n\
data: [DONE]\n";

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(CHAT_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(HOSTILE_SSE))
        .mount(&server)
        .await;

    let provider = provider_for(&server.uri(), "glm-test");
    let mut stream = provider
        .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
        .await
        .expect("open should succeed");

    let mut calls = Vec::new();
    let mut done = false;
    while let Some(ev) = stream.next().await {
        match ev {
            StreamEvent::ToolCall(t) => calls.push(t),
            StreamEvent::Done { .. } => done = true,
            StreamEvent::Error(e) => panic!("unexpected stream error: {}", e.message),
            _ => {}
        }
    }

    assert!(done, "stream must terminate despite the hostile index");
    assert_eq!(
        calls.len(),
        1,
        "only the in-range call is assembled/emitted: {calls:?}"
    );
    assert_eq!(calls[0].name, "get_time");
    assert_eq!(calls[0].id, "call_ok");
    assert!(
        calls.iter().all(|c| c.name != "pwn"),
        "the out-of-range (hostile) call must be dropped, not executed"
    );
}
