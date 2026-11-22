//! Optional standalone DSH tool profile. The host selects the pinned entry under
//! ProductDirs; workspace files cannot supply a Node command or module path.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use atomcode_capabilities::dsh::Connection;
use atomcode_harness::events::{
    AgentRequest, ModelRequest, ModelResponse, RequestError, ToolExec, ToolsExecute, TurnFinishing,
};
use atomcode_harness::seams::{LlmSvc, SessionSvc, ToolsSvc, TurnOutcome};
use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
use atomcode_plexus::{Context, Listener, Next, Plugin, Waterfall};
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) const ENTRY: &str = "dsh/runtime/0.2.2-rc.3/lib/main.mjs";
pub(crate) struct DshHost;

#[derive(Deserialize)]
struct Definition {
    name: String,
    description: String,
    parameters: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    tool_set_id: u64,
    tools: Vec<Definition>,
}

struct Runtime {
    provider: String,
    names: HashSet<String>,
    rpc: Connection,
    selections: Mutex<HashMap<String, u64>>,
}

impl Runtime {
    async fn resolve(rpc: &Connection, model: &str, provider: &str) -> Result<Selection, String> {
        let value = rpc
            .request(
                "tools/resolve",
                json!({"modelSelection":{"model":model,"provider":provider}}),
            )
            .await
            .map_err(|e| e.to_string())?;
        serde_json::from_value(value).map_err(|e| e.to_string())
    }

    async fn release(&self, id: u64) {
        let _ = self
            .rpc
            .request("tools/release", json!({"toolSetId":id}))
            .await;
    }

    async fn clear(&self, session: &str) {
        let previous = self.selections.lock().unwrap().remove(session);
        if let Some(id) = previous {
            self.release(id).await;
        }
    }
}

#[async_trait]
impl Plugin for DshHost {
    fn name(&self) -> &'static str {
        "dsh-host"
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tools", "product-dirs", "llm"]
    }
    fn description(&self) -> &'static str {
        "Standalone tools from the pinned DSH host"
    }

    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        let path = atomcode_harness::product_dirs(ctx)?.user().join(ENTRY);
        let mut command = tokio::process::Command::new("node");
        command
            .arg(&path)
            .current_dir(path.parent().ok_or("invalid DSH entry")?);
        let rpc = Connection::standalone(command).map_err(|e| e.to_string())?;
        let provider = config["provider"]
            .as_str()
            .ok_or("missing DSH provider name")?;
        let initial = tokio::time::timeout(Duration::from_secs(10), async {
            let handshake = rpc
                .request("initialize", json!({"bridgeProtocol":1}))
                .await
                .map_err(|e| e.to_string())?;
            if handshake["bridgeProtocol"] != 1
                || !handshake["capabilities"]
                    .as_array()
                    .is_some_and(|caps| caps.contains(&json!("tools.standalone")))
            {
                return Err("incompatible DSH sidecar handshake".into());
            }
            let llm = ctx.require::<LlmSvc>().map_err(|e| e.to_string())?;
            let selection = Runtime::resolve(&rpc, llm.model_name(), provider).await?;
            rpc.request("tools/release", json!({"toolSetId":selection.tool_set_id}))
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(selection.tools)
        })
        .await
        .map_err(|_| "DSH startup timed out")??;
        let runtime = Arc::new(Runtime {
            rpc,
            provider: provider.to_owned(),
            names: initial.iter().map(|d| d.name.clone()).collect(),
            selections: Default::default(),
        });
        let catalog = ctx.require::<ToolsSvc>().map_err(|e| e.to_string())?;
        for definition in initial {
            let tool: Arc<dyn Tool> = Arc::new(Proxy {
                runtime: runtime.clone(),
                definition,
            });
            catalog.register_from(&ctx.entry(), tool.clone())?;
            let catalog = catalog.clone();
            let closed = runtime.rpc.closed();
            let cleanup_catalog = catalog.clone();
            let cleanup_tool = tool.clone();
            let watch = tokio::spawn(async move {
                closed.cancelled().await;
                cleanup_catalog.unregister_instance(&cleanup_tool);
            });
            let _ = ctx.effect(move || {
                watch.abort();
                catalog.unregister_instance(&tool);
            });
        }
        let _ = ctx.on_waterfall::<AgentRequest>(runtime.clone(), false);
        let _ = ctx.on_waterfall::<ToolsExecute>(runtime.clone(), false);
        let _ = ctx.on_parallel::<TurnFinishing>(runtime);
        Ok(())
    }
}

fn session() -> Option<String> {
    Some(
        atomcode_harness::agent::current()?
            .service::<SessionSvc>()?
            .id()
            .to_owned(),
    )
}

#[async_trait]
impl Waterfall<AgentRequest> for Runtime {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        // The pinned P0 bundle contains only the stateless greet tool.
        if req.tools.iter().any(|tool| self.names.contains(&tool.name)) {
            let session =
                session().ok_or_else(|| RequestError::message("missing DSH request session"))?;
            self.clear(&session).await;
            if self.rpc.closed().is_cancelled() {
                req.tools.retain(|tool| !self.names.contains(&tool.name));
            } else {
                let llm = atomcode_harness::agent::current()
                    .and_then(|ctx| ctx.service::<LlmSvc>())
                    .ok_or_else(|| RequestError::message("missing DSH model selection"))?;
                let selection = Self::resolve(&self.rpc, llm.model_name(), &self.provider)
                    .await
                    .map_err(RequestError::message)?;
                req.tools.retain(|tool| {
                    !self.names.contains(&tool.name)
                        || selection.tools.iter().any(|d| d.name == tool.name)
                });
                self.selections
                    .lock()
                    .unwrap()
                    .insert(session, selection.tool_set_id);
            }
        }
        next.run(req).await
    }
}

#[async_trait]
impl Listener<TurnFinishing> for Runtime {
    async fn call(&self, outcome: &TurnOutcome) -> Option<()> {
        self.clear(&outcome.session_id).await;
        None
    }
}

tokio::task_local! { static CALL_ID: String; }
#[async_trait]
impl Waterfall<ToolsExecute> for Runtime {
    async fn handle(&self, call: &mut ToolExec, next: Next<'_, ToolsExecute>) -> ToolResult {
        CALL_ID.scope(call.call.id.clone(), next.run(call)).await
    }
}

struct Proxy {
    runtime: Arc<Runtime>,
    definition: Definition,
}

#[async_trait]
impl Tool for Proxy {
    fn name(&self) -> &str {
        &self.definition.name
    }
    fn description(&self) -> &str {
        &self.definition.description
    }
    fn parameters_schema(&self) -> Value {
        self.definition.parameters.clone()
    }
    fn read_only_hint(&self) -> bool {
        true
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let id = CALL_ID.try_with(Clone::clone).unwrap_or_default();
        let invoke = async {
            let args: Value = serde_json::from_str(args).map_err(|e| e.to_string())?;
            let set = session()
                .and_then(|s| self.runtime.selections.lock().unwrap().get(&s).copied())
                .ok_or("missing DSH step selection")?;
            let result = self
                .runtime
                .rpc
                .request(
                    "tool/execute",
                    json!({"toolSetId":set,"callId":id,"name":self.name(),"arguments":args}),
                )
                .await
                .map_err(|e| e.to_string())?;
            if result["callId"] != id {
                return Err("unexpected DSH result identity".into());
            }
            let outcome = &result["result"];
            let error = outcome["isError"].as_bool().ok_or("invalid DSH result")?;
            let text = outcome["content"]
                .as_array()
                .ok_or("missing DSH tool content")?
                .iter()
                .map(|b| b["text"].as_str().ok_or("unsupported DSH content"))
                .collect::<Result<Vec<_>, _>>()?
                .join("\n");
            Ok((error, text))
        };
        let (is_error, content) = tokio::select! {
            _ = ctx.cancel.cancelled() => (true,"DSH tool cancelled".into()),
            result = invoke => result.unwrap_or_else(|error:String|(true,error)),
        };
        ToolResult {
            call_id: id,
            is_error,
            content,
            images: vec![],
        }
    }
}
