use super::Runtime;
use atomcode_harness::events::StepDecision;
use atomcode_kernel::session::InjectionOrigin;
use serde_json::{json, Value};

pub(super) struct StepContext {
    pub appended: Vec<(String, InjectionOrigin)>,
    pub starts_series: bool,
}

impl Runtime {
    pub(super) async fn inject_step(
        &self,
        step: &StepDecision,
        model: &str,
    ) -> Result<StepContext, String> {
        if self
            .drive
            .as_ref()
            .is_some_and(|drive| drive.session != step.session_id)
        {
            self.refresh_members().await;
        }
        let mut messages = Vec::new();
        let mut push = |content: Vec<Value>, source: Value| {
            let id = format!(
                "claim:{}:{}:{}:{}",
                step.session_id,
                step.turn,
                step.step,
                messages.len()
            );
            messages.push(json!({"id":id,"role":"user","source":source,"content":content}));
        };
        for (text, origin) in &step.injections {
            push(
                vec![json!({"type":"text","text":text})],
                json!({"kind":"atomcode-injection","origin":origin}),
            );
        }
        if let Some(text) = &step.message {
            let mut content = vec![json!({"type":"text","text":text})];
            content.extend(step.images.iter().map(
                |image| json!({"type":"text","text":format!("[Image: {}]",image.media_type)}),
            ));
            push(content, json!({"kind":"user"}));
        }
        for (text, origin) in &step.appended {
            push(
                vec![json!({"type":"text","text":text})],
                json!({"kind":"atomcode-injection","origin":origin}),
            );
        }
        let response = self
            .rpc
            .request(
                "agent/preStep",
                json!({
                    "session":step.session_id,"turn":step.turn,"step":step.step,"messages":messages,
                    "modelSelection":{"model":model,"provider":self.provider}
                }),
            )
            .await
            .map_err(|error| error.to_string())?;
        self.verify_facts(&response)?;
        if response["kind"] == "reject" {
            return Err("DSH plugin rejected the step".into());
        }
        if response["kind"] != "enter" {
            return Err("Invalid DSH step decision".into());
        }
        let appended = response["appended"]
            .as_array()
            .ok_or("Missing appended messages")?
            .iter()
            .map(|m| {
                let id = m["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("Missing injected message ID")?;
                let source = &m["source"];
                if m["role"] != "user" || source["kind"].as_str().is_none() {
                    return Err("Invalid injected message provenance".into());
                }
                let blocks = m["content"]
                    .as_array()
                    .ok_or("Missing injected message content")?;
                let [block] = blocks.as_slice() else {
                    return Err("Expected one certified text block".into());
                };
                if block["type"] != "text" {
                    return Err("Expected injected text".into());
                }
                let text = block["text"].as_str().ok_or("Missing injected text")?;
                Ok((
                    text.to_owned(),
                    InjectionOrigin::Extension {
                        namespace: "dsh".into(),
                        id: id.into(),
                        source: source.clone(),
                    },
                ))
            })
            .collect::<Result<_, String>>()?;
        Ok(StepContext {
            appended,
            starts_series: response["startsRequestSeries"] == true,
        })
    }
}
