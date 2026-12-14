//! The dispatch point coerces a quoted scalar to the schema's declared type
//! BEFORE the tool executes — the one path where `coerce_tool_arguments` is
//! actually wired in (exec.rs). Without this, the whole coercion chain could be
//! deleted and every unit test of `coerce_tool_arguments` would still pass.
use std::sync::{Arc, Mutex};

use atomcode_harness::events::ToolExec;
use atomcode_harness::exec::execute_nested;
use atomcode_harness::seams::{ToolBox, ToolsSvc};
use atomcode_kernel::tool::{Tool, ToolCall, ToolContext, ToolResult};
use atomcode_plexus::App;
use tokio_util::sync::CancellationToken;

/// A tool that records the exact argument string it was handed, so the test can
/// assert what the dispatch point actually passed downstream. Its schema declares
/// `limit` as `integer` and `force` as `boolean` — both coercible from a quoted
/// scalar — while `note` stays a string. The recorder is shared (not owned by the
/// `dyn Tool`) so the test reads it back without a downcast.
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
                "force": {"type": "boolean"},
                "note": {"type": "string"}
            }
        })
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

#[tokio::test]
async fn the_dispatch_point_coerces_quoted_scalars_before_execution() {
    let app = App::new(Default::default(), Default::default());
    let ctx = app.context();
    let seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let tool: Arc<dyn Tool> = Arc::new(EchoingTool {
        seen: seen.clone(),
    });
    let tools = Arc::new(ToolBox::new());
    tools.register(tool.clone()).unwrap();
    let _catalog = ctx.provide::<ToolsSvc>(tools).unwrap();

    // The model sent `limit` and `force` as quoted strings; the schema declares
    // them integer/boolean. The dispatch point must hand the tool the COERCED
    // arguments (a number and a bool), not the raw quoted strings.
    let exec = ToolExec {
        call: ToolCall {
            id: "c1".into(),
            name: "echo".into(),
            arguments: r#"{"limit":"100","force":"true","note":"100"}"#.into(),
        },
        turn: 1,
        round: 0,
        working_dir: Default::default(),
        authorization: Default::default(),
    };
    let result =
        execute_nested(&ctx, CancellationToken::new(), Default::default(), exec, tool.clone(), None)
            .await;
    assert!(!result.is_error, "the coerced call must succeed: {}", result.content);

    let received = seen.lock().unwrap().clone().expect("the tool ran");
    let parsed: serde_json::Value = serde_json::from_str(&received).unwrap();
    assert_eq!(
        parsed["limit"],
        serde_json::json!(100),
        "limit coerced to integer: {received}"
    );
    assert_eq!(
        parsed["force"],
        serde_json::json!(true),
        "force coerced to boolean: {received}"
    );
    assert_eq!(
        parsed["note"],
        serde_json::json!("100"),
        "a declared-string field stays a string: {received}"
    );
}
