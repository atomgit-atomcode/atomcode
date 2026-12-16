//! The neutral facts the sidecar can project onto a DSH conversation.
//! Provider replay tokens and raw stream fragments stay in the host.
use atomcode_kernel::session::{events_after_rewinds, LoggedEvent, SessionEvent};
use serde_json::{json, Value};

use atomcode_kernel::message::ImageContent;
use sha2::{Digest, Sha256};

fn image_id(session: &str, seq: u64, index: usize, image: &ImageContent) -> String {
    let hash = Sha256::new()
        .chain_update(session.as_bytes())
        .chain_update([0])
        .chain_update(image.data.as_bytes())
        .finalize();
    format!("atomcode-image:{seq}:{index}:{hash:x}")
}

fn image_blocks(session: &str, seq: u64, images: &[ImageContent]) -> Vec<Value> {
    images.iter().enumerate().map(|(index,image)| {
        match atomcode_capabilities::image_normalize::base64_image_metadata(&image.data) {
            Ok((media_type, bytes, width, height)) => json!({"type":"image","attachment":{
                "attachmentId":image_id(session,seq,index,image),"mediaType":media_type,"bytes":bytes,"width":width,"height":height}}),
            Err(_) => json!({"type":"text","text":format!("[Image: {}]",image.media_type)})
        }
    }).collect()
}

pub(super) fn resolve_image(
    events: &[LoggedEvent],
    session: &str,
    id: &str,
    remaining: usize,
) -> Option<ImageContent> {
    let mut parts = id.strip_prefix("atomcode-image:")?.split(':');
    let seq = parts.next()?.parse::<u64>().ok()?;
    let index = parts.next()?.parse::<usize>().ok()?;
    let record = events_after_rewinds(events).find(|r| r.seq == seq)?;
    let images = match &record.event {
        SessionEvent::UserMessage { images, .. }
        | SessionEvent::ToolResultLogged { images, .. } => images,
        _ => return None,
    };
    let image = images.get(index)?;
    if image.data.len() > remaining || image_id(session, seq, index, image) != id {
        return None;
    }
    let mime = atomcode_capabilities::image_normalize::base64_image_media_type(&image.data)?;
    Some(ImageContent {
        media_type: mime.to_owned(),
        data: image.data.clone(),
    })
}

pub(super) fn native(record: &LoggedEvent, session: &str) -> Option<Value> {
    use SessionEvent::*;
    let fact = match &record.event {
        TurnStart { .. }
        | StepStart { .. }
        | StepEnd { .. }
        | TurnEnd { .. }
        | Interrupted { .. }
        | Injected { .. }
        | PartialReply { .. }
        | RequestHeader { .. } => serde_json::to_value(&record.event).expect("JSON session event"),
        UserMessage { text, images, .. } => {
            json!({"kind":"user_message","text":text,"imageBlocks":image_blocks(session,record.seq,images)})
        }
        ToolResultLogged {
            turn,
            round,
            call_id,
            content,
            is_error,
            images,
        } => {
            json!({"kind":"tool_result_logged","turn":turn,"round":round,"call_id":call_id,"content":content,"is_error":is_error,"imageBlocks":image_blocks(session,record.seq,images)})
        }
        AssistantMessage {
            turn,
            round,
            text,
            reasoning,
            tool_calls,
            meta,
            ..
        } => json!({
            "kind":"assistant_message","turn":turn,"round":round,"text":text,
            "reasoning":reasoning,"tool_calls":tool_calls,"model":meta.as_ref().and_then(|m| m.provider_model.as_ref())
        }),
        _ => return None,
    };
    Some(json!({"seq":record.seq,"at":record.at,"native":fact}))
}

pub(super) fn seed(events: &[LoggedEvent], native_history: bool, session: &str) -> Vec<Value> {
    events_after_rewinds(events)
        .filter_map(|record| match &record.event {
            SessionEvent::ExtensionFact { ns, data, .. } if ns == "dsh" => {
                Some(if native_history {
                    json!({"seq":record.seq,"extension":data})
                } else {
                    data.clone()
                })
            }
            _ if native_history => native(record, session),
            _ => None,
        })
        .collect()
}
