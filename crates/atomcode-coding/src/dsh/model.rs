//! Model streams belong to the mounted provider and session. A sidecar only
//! receives an opaque grant and cannot select a billing session or credentials.
use anyhow::{anyhow, bail, ensure, Result};
use atomcode_kernel::message::Message;
use atomcode_kernel::provider::{ChatOptions, LlmProvider, ReasoningEffort};
use atomcode_kernel::stream::{StreamEvent, TokenUsage};
use atomcode_kernel::tool::{ToolCall, ToolDef};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Generation {
    provider: String,
    model: String,
    messages: Vec<Input>,
    system: Option<String>,
    // Optional DSH transport metadata. The native provider selects its own route.
    #[serde(rename = "purpose")]
    _purpose: Option<String>,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    reasoning_effort: Option<String>,
    #[serde(default)]
    tools: Vec<Declaration>,
    // DSH has already projected its declaration history onto this route's tool list.
    #[serde(rename = "toolHistory")]
    _tool_history: Option<serde::de::IgnoredAny>,
}
#[derive(Deserialize)]
struct Declaration {
    name: String,
    description: String,
    parameters: Value,
}
struct ProviderRequest {
    messages: Vec<Message>,
    tools: Vec<ToolDef>,
    options: ChatOptions,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    tool_call_id: Option<String>,
    #[serde(default)]
    is_error: bool,
    role: String,
    content: Vec<Value>,
}
impl Generation {
    fn request(
        self,
        provider: &str,
        model: &str,
        vision: bool,
        resolve: impl Fn(&str, usize) -> Option<atomcode_kernel::message::ImageContent>,
    ) -> Result<ProviderRequest> {
        ensure!(
            self.provider == provider && self.model == model,
            "Plugin model selection changed"
        );
        let mut tools = Vec::new();
        for tool in self.tools {
            ensure!(
                !tool.name.is_empty() && tool.parameters.is_object(),
                "Invalid plugin tool declaration"
            );
            tools.push(ToolDef {
                name: tool.name,
                description: tool.description,
                parameters: tool.parameters,
            });
        }
        let mut messages: Vec<_> = self.system.into_iter().map(Message::system).collect();
        let mut remaining = 32 * 1024 * 1024;
        for input in self.messages {
            let mut text = String::new();
            let mut reasoning = String::new();
            let mut calls = Vec::new();
            let mut images = Vec::new();
            for block in input.content {
                let output = match block["type"].as_str() {
                    Some("tool-call") if input.role == "assistant" => {
                        calls.push(serde_json::from_value::<ToolCall>(block)?);
                        continue;
                    }
                    Some("session-image") if vision && input.role == "user" => {
                        let image = block["id"]
                            .as_str()
                            .and_then(|id| resolve(id, remaining))
                            .ok_or_else(|| {
                                anyhow!("Session image unavailable or request too large")
                            })?;
                        remaining -= image.data.len();
                        images.push(image);
                        continue;
                    }
                    Some("input-image") if vision && input.role == "user" => {
                        let image: atomcode_kernel::message::ImageContent =
                            serde_json::from_value(block)?;
                        ensure!(
                            matches!(
                                image.media_type.as_str(),
                                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                            ) && !image.data.is_empty(),
                            "Invalid plugin image"
                        );
                        remaining = remaining
                            .checked_sub(image.data.len())
                            .ok_or_else(|| anyhow!("Plugin image request too large"))?;
                        images.push(image);
                        continue;
                    }
                    Some("text") => &mut text,
                    Some("reasoning") if input.role == "assistant" => &mut reasoning,
                    _ => bail!("Unsupported plugin model content for {}", input.role),
                };
                output.push_str(
                    block["text"]
                        .as_str()
                        .ok_or_else(|| anyhow!("Invalid plugin model text"))?,
                );
            }
            messages.push(match input.role.as_str() {
                "system" | "developer" => Message::system(text),
                "user" => Message::user_with_images(text, images),
                "tool" => Message::tool_result(
                    input
                        .tool_call_id
                        .ok_or_else(|| anyhow!("Missing plugin tool result ID"))?,
                    text,
                    input.is_error,
                ),
                "assistant" => {
                    let mut message = Message::assistant(text, calls);
                    message.reasoning = (!reasoning.is_empty()).then_some(reasoning);
                    message
                }
                _ => bail!("Unsupported plugin model message role"),
            });
        }
        let effort = ReasoningEffort::from_config(self.reasoning_effort.as_deref());
        ensure!(
            effort.is_some() || self.reasoning_effort.is_none(),
            "Unsupported plugin reasoning effort"
        );
        Ok(ProviderRequest {
            messages,
            tools,
            options: ChatOptions {
                temperature: self.temperature,
                max_tokens: self.max_tokens,
                reasoning_effort: effort,
                ..Default::default()
            },
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    grant: Uuid,
    call: Uuid,
    generation: Option<Generation>,
}
type Key = (Uuid, Uuid);
struct Call {
    stop: CancellationToken,
    chunks: tokio::sync::Mutex<mpsc::Receiver<Result<Value>>>,
}
#[derive(Default)]
pub(super) struct Models {
    pub(super) lifetime: CancellationToken,
    grants: HashMap<Uuid, String>,
    calls: Arc<Mutex<HashMap<Key, Arc<Call>>>>,
}

impl Models {
    pub fn grant(&mut self, package: &str) -> Uuid {
        let grant = Uuid::new_v4();
        self.grants.insert(grant, package.to_owned());
        grant
    }

    pub async fn invoke(
        &self,
        method: &str,
        params: Value,
        provider: Arc<dyn LlmProvider>,
        selection: (&str, &str),
        resolve: impl Fn(&str, usize) -> Option<atomcode_kernel::message::ImageContent> + Send,
        stop: CancellationToken,
        closed: CancellationToken,
        cancel: CancellationToken,
    ) -> Result<Value> {
        let req: Request = serde_json::from_value(params)?;
        ensure!(
            self.grants.contains_key(&req.grant),
            "Plugin model access is unavailable"
        );
        let key = (req.grant, req.call);
        match method {
            "llm/open" => {
                let generation = req
                    .generation
                    .ok_or_else(|| anyhow!("Missing plugin model request"))?
                    .request(
                        selection.0,
                        selection.1,
                        provider.supports_vision(),
                        resolve,
                    )?;
                ensure!(
                    !self.lifetime.is_cancelled()
                        && !cancel.is_cancelled()
                        && !stop.is_cancelled()
                        && !closed.is_cancelled(),
                    "Plugin model request cancelled"
                );
                let (out, chunks) = mpsc::channel(1);
                let end = self.lifetime.child_token();
                let call = Arc::new(Call {
                    stop: end.clone(),
                    chunks: tokio::sync::Mutex::new(chunks),
                });
                {
                    let mut calls = self.calls.lock().unwrap();
                    ensure!(
                        calls.len() < 16 && !calls.contains_key(&key),
                        "Too many or duplicate plugin model calls"
                    );
                    calls.insert(key, call.clone());
                }
                let calls = self.calls.clone();
                tokio::spawn(async move {
                    let run = async {
                        if let Err(error) = generate(provider, generation, &out).await {
                            let _ = out.send(Err(error)).await;
                        }
                        // Keep the final buffered chunk readable until the consumer closes.
                        out.closed().await;
                    };
                    tokio::select! { biased;
                        _=end.cancelled()=>{}, _=stop.cancelled()=>{}, _=closed.cancelled()=>{},
                        _=tokio::time::sleep(std::time::Duration::from_secs(300))=>{}, _=run=>{}
                    }
                    end.cancel();
                    let mut active = calls.lock().unwrap();
                    if active
                        .get(&key)
                        .is_some_and(|current| Arc::ptr_eq(current, &call))
                    {
                        active.remove(&key);
                    }
                });
                Ok(Value::Null)
            }
            "llm/next" => {
                let call = self
                    .calls
                    .lock()
                    .unwrap()
                    .get(&key)
                    .cloned()
                    .ok_or_else(|| anyhow!("Plugin model stream expired"))?;
                let mut chunks = call
                    .chunks
                    .try_lock()
                    .map_err(|_| anyhow!("Concurrent read of plugin model stream"))?;
                tokio::select! { biased;
                    _=cancel.cancelled()=>{call.stop.cancel();bail!("Plugin model read cancelled")},
                    _=closed.cancelled()=>bail!("Plugin model disconnected"),
                    _=stop.cancelled()=>bail!("Plugin model retired"),
                    _=call.stop.cancelled()=>bail!("Plugin model stream closed"),
                    result=chunks.recv()=>result.ok_or_else(||anyhow!("Plugin model stream ended"))?,
                }
            }
            "llm/close" => {
                if let Some(call) = self.calls.lock().unwrap().remove(&key) {
                    call.stop.cancel();
                }
                Ok(Value::Null)
            }
            _ => bail!("Unknown plugin model operation"),
        }
    }
}

async fn generate(
    provider: Arc<dyn LlmProvider>,
    request: ProviderRequest,
    out: &mpsc::Sender<Result<Value>>,
) -> Result<()> {
    let mut stream = provider
        .chat_stream(&request.messages, &request.tools, &request.options)
        .await
        .map_err(|_| anyhow!("Could not open plugin model stream"))?;
    let mut index = 0;
    let mut called = false;
    let mut block: Option<(&str, String)> = None;
    let mut usage = TokenUsage::default();
    let send = |value| async move {
        out.send(Ok(value))
            .await
            .map_err(|_| anyhow!("Plugin model consumer closed"))
    };
    while let Some(event) = stream.next().await {
        let (kind, delta) = match event {
            StreamEvent::TextDelta(text) => ("text", text),
            StreamEvent::Reasoning(text) => ("reasoning", text),
            StreamEvent::ResponseId(_)
            | StreamEvent::ResponseModel(_)
            | StreamEvent::ReasoningSignature { .. } => continue,
            StreamEvent::Usage(tokens) => {
                usage.merge_max(tokens);
                send(json!({"type":"usage","usage":{"inputTokens":usage.prompt.saturating_sub(usage.cached),"outputTokens":usage.completion,"cacheReadTokens":usage.cached}})).await?;
                continue;
            }
            StreamEvent::Done { truncated } => {
                if let Some((kind, text)) = block.take() {
                    send(
                        json!({"type":"block-end","index":index,"block":{"type":kind,"text":text}}),
                    )
                    .await?;
                }
                send(json!({"type":"finish","reason":{"kind":if truncated {"max-tokens"} else if called {"tool-calls"} else {"stop"}}})).await?;
                return Ok(());
            }
            StreamEvent::Error(_) => bail!("Plugin model provider returned an error"),
            // Providers always deliver an assembled call, even when they also
            // emit display-only deltas. Publish one complete DSH block per call.
            StreamEvent::ToolCallDelta { .. } => continue,
            StreamEvent::ToolCall(call) => {
                ensure!(
                    request.tools.iter().any(|t| t.name == call.name),
                    "Unexpected tool call from plugin model"
                );
                if let Some((kind, text)) = block.take() {
                    send(
                        json!({"type":"block-end","index":index,"block":{"type":kind,"text":text}}),
                    )
                    .await?;
                    index += 1;
                }
                send(json!({"type":"block-start","index":index,"blockType":"tool-call"})).await?;
                send(json!({"type":"tool-call-delta","index":index,"id":call.id,"name":call.name,"argumentsDelta":call.arguments})).await?;
                send(json!({"type":"block-end","index":index,"block":{"type":"tool-call","id":call.id,"name":call.name,"arguments":call.arguments}})).await?;
                index += 1;
                called = true;
                continue;
            }
            StreamEvent::Malformed => bail!("Malformed plugin model response"),
        };
        if block.as_ref().map(|(name, _)| *name) != Some(kind) {
            if let Some((prior, text)) = block.take() {
                send(json!({"type":"block-end","index":index,"block":{"type":prior,"text":text}}))
                    .await?;
                index += 1;
            }
            send(json!({"type":"block-start","index":index,"blockType":kind})).await?;
            block = Some((kind, String::new()));
        }
        let buffer = &mut block.as_mut().unwrap().1;
        ensure!(
            buffer.len().saturating_add(delta.len()) <= 4 * 1024 * 1024,
            "Plugin model block too large"
        );
        buffer.push_str(&delta);
        send(json!({"type":if kind=="text" {"text-delta"} else {"reasoning-delta"},"index":index,"text":delta})).await?;
    }
    bail!("Plugin model stream ended without a finish")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auxiliary_requests_preserve_system_and_assistant_reasoning() {
        let generation: Generation = serde_json::from_value(json!({
            "provider":"fixture","model":"fixture","purpose":"summary","messages":[
                {"role":"system","content":[{"type":"text","text":"instructions"}]},
                {"role":"assistant","content":[{"type":"reasoning","text":"prior reasoning"},{"type":"text","text":"reply"}]}
            ]
        })).unwrap();
        let request = generation
            .request("fixture", "fixture", false, |_, _| None)
            .unwrap();
        assert_eq!(request.messages[0], Message::system("instructions"));
        let mut expected = Message::assistant("reply", vec![]);
        expected.reasoning = Some("prior reasoning".to_owned());
        assert_eq!(request.messages[1], expected);
    }

    #[test]
    fn plugin_tool_results_keep_call_ids_errors_and_raw_arguments() {
        let generation: Generation = serde_json::from_value(json!({
            "provider":"fixture","model":"fixture",
            "tools":[{"name":"lookup","description":"Read an item","parameters":{"type":"object"}}],
            "toolHistory":{"tools":[],"updates":[]},
            "messages":[
                {"role":"assistant","content":[{"type":"tool-call","id":"a","name":"lookup","arguments":"{}"},
                    {"type":"tool-call","id":"b","name":"lookup","arguments":"{  }"}]},
                {"role":"tool","toolCallId":"b","isError":true,"content":[{"type":"text","text":"missing"}]},
                {"role":"tool","toolCallId":"a","content":[{"type":"text","text":"found"}]}
            ]
        })).unwrap();
        let request = generation
            .request("fixture", "fixture", false, |_, _| None)
            .unwrap();
        assert_eq!(request.tools[0].parameters, json!({"type":"object"}));
        assert_eq!(request.messages[0].tool_calls[1].arguments, "{  }");
        assert_eq!(
            request.messages[1],
            Message::tool_result("b", "missing", true)
        );
        assert_eq!(
            request.messages[2],
            Message::tool_result("a", "found", false)
        );
    }

    #[test]
    fn user_images_follow_the_native_provider_capability() {
        let frame = json!({"provider":"fixture","model":"fixture","messages":[{"role":"user","content":[
            {"type":"text","text":"look"},{"type":"input-image","media_type":"image/png","data":"AQID"}
        ]}]});
        let parse = || serde_json::from_value::<Generation>(frame.clone()).unwrap();
        assert!(parse()
            .request("fixture", "fixture", false, |_, _| None)
            .is_err());
        let request = parse()
            .request("fixture", "fixture", true, |_, _| None)
            .unwrap();
        assert_eq!(request.messages[0].text, "look");
        assert_eq!(request.messages[0].images[0].data, "AQID");
        assert_eq!(request.messages[0].images[0].media_type, "image/png");
    }

    #[test]
    fn session_image_is_stable_on_resume_and_rejected_after_rewind() {
        use super::super::history;
        use atomcode_kernel::session::{LoggedEvent, RewindScope, SessionEvent};
        let image = atomcode_kernel::message::ImageContent {
            media_type:"image/png".to_owned(), data:"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".to_owned()
        };
        let mut events = vec![
            LoggedEvent {
                seq: 1,
                at: 0,
                event: SessionEvent::TurnStart { turn: 1 },
            },
            LoggedEvent {
                seq: 2,
                at: 0,
                event: SessionEvent::UserMessage {
                    turn: 1,
                    text: "picture".into(),
                    images: vec![image.clone()],
                },
            },
        ];
        let live = history::native(&events[1], "lead").unwrap();
        assert_eq!(history::seed(&events, true, "lead")[1], live);
        let attachment = &live["native"]["imageBlocks"][0]["attachment"];
        assert_eq!(attachment["width"], 1);
        assert!(!live.to_string().contains(&image.data));
        let request = || {
            serde_json::from_value::<Generation>(json!({
            "provider":"fixture","model":"fixture","messages":[{"role":"user","content":[{"type":"session-image","id":attachment["attachmentId"]}]}]
        })).unwrap()
        };
        let resolve = |session, events: &[LoggedEvent]| {
            request().request("fixture", "fixture", true, |id, budget| {
                history::resolve_image(events, session, id, budget)
            })
        };
        assert_eq!(
            resolve("lead", &events).unwrap().messages[0].images,
            [image]
        );
        assert!(resolve("member", &events).is_err());
        events.push(LoggedEvent {
            seq: 3,
            at: 0,
            event: SessionEvent::Rewound {
                turn: 1,
                to: 1,
                scope: RewindScope::Conversation,
            },
        });
        assert!(resolve("lead", &events).is_err());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn retiring_a_mount_closes_existing_calls_and_refuses_its_grants() {
        let mut models = Models::default();
        let grant = models.grant("test-plugin");
        let call = Uuid::new_v4();
        let params = json!({"grant":grant,"call":call,"generation":{
            "provider":"fixture","model":"fixture","messages":[]
        }});
        let invoke = |method, params| {
            models.invoke(
                method,
                params,
                crate::on_harness::signed_out_provider(),
                ("fixture", "fixture"),
                |_, _| None,
                CancellationToken::new(),
                CancellationToken::new(),
                CancellationToken::new(),
            )
        };
        invoke("llm/open", params.clone()).await.unwrap();
        models.lifetime.cancel();
        let error = invoke("llm/next", json!({"grant":grant,"call":call}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("closed"));
        assert!(invoke("llm/open", params)
            .await
            .unwrap_err()
            .to_string()
            .contains("cancelled"));
        tokio::task::yield_now().await;
        assert!(models.calls.lock().unwrap().is_empty());
    }
}
