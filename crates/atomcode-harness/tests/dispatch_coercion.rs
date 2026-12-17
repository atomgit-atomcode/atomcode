//! Exercise schema repair through the actual dispatch path.
use std::sync::{Arc, Mutex};

use atomcode_harness::events::ToolExec;
use atomcode_harness::exec::execute_nested;
use atomcode_harness::seams::{ToolBox, ToolDispatch, ToolDispatchSvc, ToolPreparation, ToolsSvc};
use atomcode_kernel::tool::{Tool, ToolCall, ToolContext, ToolResult};
use atomcode_plexus::App;
use futures::future::BoxFuture;
use tokio_util::sync::CancellationToken;

/// A tool that records the exact argument string it was handed, so the test can
/// assert what the dispatch point actually passed downstream. Its schema declares
/// `limit` as `integer`, `rate` as `number` and `force` as `boolean` — all three
/// coercible from a quoted scalar — while `note` stays a string. The recorder is
/// shared (not owned by the `dyn Tool`) so the test reads it back without a
/// downcast.
struct EchoingTool {
    seen: Arc<Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl Tool for EchoingTool {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "Echoes the arguments it was given"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "limit": {"type": "integer"},
                "rate": {"type": "number"},
                "force": {"type": "boolean"},
                "note": {"type": "string"}
            }
        })
    }
    fn risk(&self, args: &str) -> atomcode_kernel::tool::RiskLevel {
        use atomcode_kernel::tool::RiskLevel;
        if serde_json::from_str::<serde_json::Value>(args).unwrap()["force"].as_bool() == Some(true)
        {
            RiskLevel::Risky
        } else {
            RiskLevel::Safe
        }
    }
    async fn execute(&self, args: &str, _ctx: &ToolContext) -> ToolResult {
        *self.seen.lock().unwrap() = Some(args.to_string());
        ToolResult {
            call_id: String::new(),
            content: "ok".into(),
            is_error: false,
            images: vec![],
        }
    }
}

/// The recorder shared between the test and the `dyn Tool` it drives.
type SeenBox = Arc<Mutex<Option<String>>>;

/// Drive one call through the dispatch point and return what the tool received.
async fn dispatch(seen: &SeenBox, arguments: &str) -> serde_json::Value {
    let app = App::new(Default::default(), Default::default());
    let ctx = app.context();
    let tool: Arc<dyn Tool> = Arc::new(EchoingTool { seen: seen.clone() });
    let tools = Arc::new(ToolBox::new());
    tools.register(tool.clone()).unwrap();
    let _catalog = ctx.provide::<ToolsSvc>(tools).unwrap();
    let exec = ToolExec {
        call: ToolCall {
            id: "c1".into(),
            name: "echo".into(),
            arguments: arguments.into(),
        },
        turn: 1,
        round: 0,
        working_dir: Default::default(),
        authorization: Default::default(),
    };
    let result = execute_nested(
        &ctx,
        CancellationToken::new(),
        Default::default(),
        exec,
        tool.clone(),
        None,
    )
    .await;
    assert!(
        !result.is_error,
        "the call must succeed: {}",
        result.content
    );
    let received = seen.lock().unwrap().clone().expect("the tool ran");
    serde_json::from_str(&received).unwrap()
}

#[tokio::test]
async fn the_dispatch_point_coerces_quoted_scalars_before_execution() {
    // All three coercible branches (integer, number, boolean) are exercised on
    // the end-to-end dispatch path, plus a declared-string field that must stay
    // a string. The `number` branch is the one with the precision history — pin
    // it here so a future branch reorder cannot silently change it.
    let seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let parsed = dispatch(
        &seen,
        r#"{"limit":"100","rate":"1.5","force":"true","note":"100"}"#,
    )
    .await;
    assert_eq!(
        parsed["limit"],
        serde_json::json!(100),
        "integer branch: {parsed:?}"
    );
    assert_eq!(
        parsed["rate"],
        serde_json::json!(1.5),
        "number branch: {parsed:?}"
    );
    assert_eq!(
        parsed["force"],
        serde_json::json!(true),
        "boolean branch: {parsed:?}"
    );
    assert_eq!(
        parsed["note"],
        serde_json::json!("100"),
        "declared-string stays: {parsed:?}"
    );
}

#[tokio::test]
async fn the_dispatch_point_passes_unparsable_and_malformed_values_through() {
    // The core guarantee: the coercion neither widens nor narrows what a tool
    // accepts. An unparsable value for a declared-integer field and a
    // malformed-JSON argument both reach the tool VERBATIM — the tool's own
    // validation still rejects them, exactly as before the coercion existed.
    let seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let parsed = dispatch(&seen, r#"{"limit":"abc","note":"x"}"#).await;
    assert_eq!(
        parsed["limit"],
        serde_json::json!("abc"),
        "an unparsable declared-integer value stays a string: {parsed:?}"
    );
    assert_eq!(parsed["note"], serde_json::json!("x"), "{parsed:?}");

    let seen2: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let malformed = "{not json";
    let app = App::new(Default::default(), Default::default());
    let ctx = app.context();
    let tool: Arc<dyn Tool> = Arc::new(EchoingTool {
        seen: seen2.clone(),
    });
    let tools = Arc::new(ToolBox::new());
    tools.register(tool.clone()).unwrap();
    let _catalog = ctx.provide::<ToolsSvc>(tools).unwrap();
    let exec = ToolExec {
        call: ToolCall {
            id: "c2".into(),
            name: "echo".into(),
            arguments: malformed.into(),
        },
        turn: 1,
        round: 0,
        working_dir: Default::default(),
        authorization: Default::default(),
    };
    let result = execute_nested(
        &ctx,
        CancellationToken::new(),
        Default::default(),
        exec,
        tool.clone(),
        None,
    )
    .await;
    assert!(
        !result.is_error,
        "the malformed call must still run: {}",
        result.content
    );
    let received = seen2.lock().unwrap().clone().expect("the tool ran");
    assert_eq!(
        received, malformed,
        "malformed JSON reaches the tool byte-for-byte: {received:?}"
    );
}

/// Both observations must match what the tool actually executes.
struct ArgsRecorder {
    prepared_args: Mutex<Option<String>>,
    dispatched_args: Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl ToolDispatch for ArgsRecorder {
    async fn prepare(
        &self,
        call: &ToolCall,
        _: &Arc<dyn Tool>,
    ) -> Result<Option<ToolPreparation>, String> {
        *self.prepared_args.lock().unwrap() = Some(call.arguments.clone());
        Ok(Some(ToolPreparation {
            generation: 1,
            token: "test".into(),
            ask_reason: None,
        }))
    }
    async fn dispatch(
        &self,
        call: &ToolCall,
        _: &ToolContext,
        _: &Arc<dyn Tool>,
        _: &ToolPreparation,
        _: bool,
        body: BoxFuture<'_, ToolResult>,
    ) -> ToolResult {
        *self.dispatched_args.lock().unwrap() = Some(call.arguments.clone());
        body.await
    }
}

#[tokio::test]
async fn preparation_dispatch_and_execution_share_the_same_repaired_bytes() {
    let app = App::new(Default::default(), Default::default());
    let ctx = app.context();
    let seen: SeenBox = Arc::new(Mutex::new(None));
    let tool: Arc<dyn Tool> = Arc::new(EchoingTool { seen: seen.clone() });
    let tools = Arc::new(ToolBox::new());
    tools.register(tool.clone()).unwrap();
    let _catalog = ctx.provide::<ToolsSvc>(tools).unwrap();
    let recorder = Arc::new(ArgsRecorder {
        prepared_args: Mutex::new(None),
        dispatched_args: Mutex::new(None),
    });
    let _dispatch = ctx.provide::<ToolDispatchSvc>(recorder.clone()).unwrap();
    let original = r#"{"limit":"100","note":"keep"}"#;
    let exec = ToolExec {
        call: ToolCall {
            id: "c3".into(),
            name: "echo".into(),
            arguments: original.into(),
        },
        turn: 1,
        round: 0,
        working_dir: Default::default(),
        authorization: Default::default(),
    };
    let result = execute_nested(
        &ctx,
        CancellationToken::new(),
        Default::default(),
        exec,
        tool.clone(),
        None,
    )
    .await;
    assert!(
        !result.is_error,
        "the coerced call must succeed: {}",
        result.content
    );

    let prepared = recorder
        .prepared_args
        .lock()
        .unwrap()
        .clone()
        .expect("prepare ran");
    let dispatched = recorder
        .dispatched_args
        .lock()
        .unwrap()
        .clone()
        .expect("dispatch ran");
    let received = seen.lock().unwrap().clone().expect("the tool ran");
    assert_eq!(prepared, received);
    assert_eq!(dispatched, received);
    let parsed: serde_json::Value = serde_json::from_str(&received).unwrap();
    assert_eq!(
        parsed["limit"],
        serde_json::json!(100),
        "the tool must receive the COERCED arguments: {received:?}"
    );
}

#[tokio::test]
async fn a_quoted_flag_cannot_pass_a_gate_that_denies_the_typed_value() {
    use atomcode_harness::plugins::policy::{ApprovalPlugin, RepairArgsPlugin};
    use atomcode_plexus::Plugin;
    let app = App::new(Default::default(), Default::default());
    let ctx = app.context();
    let seen = Arc::new(Mutex::new(None));
    let tools = Arc::new(ToolBox::new());
    tools
        .register(Arc::new(EchoingTool { seen: seen.clone() }))
        .unwrap();
    let _catalog = ctx.provide::<ToolsSvc>(tools).unwrap();
    ApprovalPlugin
        .apply(&ctx, &serde_json::Value::Null)
        .await
        .unwrap();
    RepairArgsPlugin
        .apply(&ctx, &serde_json::Value::Null)
        .await
        .unwrap();
    for input in [
        r#"{"force":true}"#,
        r#"{"force":"true"}"#,
        r#"{"force":"true",}"#,
    ] {
        let exec = ToolExec {
            call: ToolCall {
                id: "risk".into(),
                name: "echo".into(),
                arguments: input.into(),
            },
            turn: 1,
            round: 0,
            working_dir: Default::default(),
            authorization: Default::default(),
        };
        let result = atomcode_harness::exec::execute_one(
            &ctx,
            CancellationToken::new(),
            Default::default(),
            exec,
        )
        .await;
        assert!(
            result.is_error && result.content.contains("risky"),
            "{input}: {}",
            result.content
        );
        assert!(seen.lock().unwrap().is_none());
    }
}
