//! `POST /chat/steer`: a message sent into the `/chat` turn that is running.
//!
//! Every `/chat` request has a runtime of its own, which ends with its turn. A
//! message can arrive just as the turn finishes, and the agent then answers it
//! in a turn of its own. So the reader of the turn's events keeps a record of
//! each message here, and does not end the runtime while one is on its way.

use std::collections::HashMap;
use std::sync::Mutex;

use atomcode_coding::{CodingRuntimeHandle, RuntimeError, SubmitReceipt, UserInput};
use atomcode_kernel::message::ImageContent;
use axum::{extract::State, response::IntoResponse, Json};
use futures::FutureExt as _;

use crate::{AppState, ImageInput};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Sent to the runtime, and not answered yet.
    Waiting,
    /// In the conversation.
    Taken,
    /// Never reached the model.
    Withdrawn,
}

#[derive(Default)]
struct Steers {
    /// The turn is over, or is being stopped.
    closed: bool,
    messages: HashMap<String, Fate>,
}

impl Steers {
    fn waiting(&self) -> bool {
        self.messages.values().any(|fate| *fate == Fate::Waiting)
    }
}

/// The messages sent into one `/chat` turn.
#[derive(Default)]
pub(crate) struct ChatSteers {
    steers: Mutex<Steers>,
    changed: tokio::sync::Notify,
}

#[derive(Debug)]
pub(crate) enum SteerError {
    NotRunning,
    Refused(RuntimeError),
}

impl ChatSteers {
    fn lock(&self) -> std::sync::MutexGuard<'_, Steers> {
        self.steers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Send `input` into the running turn under the client's own `id`. The same
    /// id sent again is the same message.
    pub(crate) async fn send(
        &self,
        handle: &CodingRuntimeHandle,
        id: String,
        input: UserInput,
    ) -> Result<(), SteerError> {
        let submit = handle.submit_tagged(id.clone(), input);
        tokio::pin!(submit);
        let sent = {
            let mut steers = self.lock();
            if let Some(Fate::Waiting | Fate::Taken) = steers.messages.get(&id) {
                return Ok(());
            }
            if steers.closed {
                return Err(SteerError::NotRunning);
            }
            steers.messages.insert(id.clone(), Fate::Waiting);
            // The first poll puts the message on the runtime's channel. Under
            // the lock, so a stop finds it either sent or refused: it cannot
            // open a turn behind the stop.
            submit.as_mut().now_or_never()
        };
        let answer = match sent {
            Some(answer) => answer,
            None => submit.await,
        };
        if matches!(answer, Err(_) | Ok(SubmitReceipt::NotSent { .. })) {
            self.withdrawn(&id);
        }
        if let Err(error) = answer {
            return Err(SteerError::Refused(error));
        }
        match self.lock().messages.get(&id) {
            Some(Fate::Withdrawn) | None => Err(SteerError::NotRunning),
            _ => Ok(()),
        }
    }

    /// As `send` leaves a message whose answer has not come.
    #[cfg(test)]
    pub(crate) fn hold(&self, id: &str) {
        self.lock().messages.insert(id.into(), Fate::Waiting);
    }

    fn settle(&self, id: &str, fate: Fate) -> bool {
        let known = match self.lock().messages.get_mut(id) {
            Some(held) if *held == Fate::Waiting => {
                *held = fate;
                true
            }
            _ => false,
        };
        if known {
            self.changed.notify_one();
        }
        known
    }

    /// A turn took the message. `false` when it is not one of these.
    pub(crate) fn taken(&self, id: &str) -> bool {
        self.settle(id, Fate::Taken)
    }

    /// A stop took the message back. `false` when it is not one of these.
    pub(crate) fn withdrawn(&self, id: &str) -> bool {
        self.settle(id, Fate::Withdrawn)
    }

    /// Nothing more goes into this turn.
    pub(crate) fn stop(&self) {
        self.lock().closed = true;
    }

    /// End the turn, unless a message is still on its way to the model.
    pub(crate) fn close(&self) -> bool {
        let mut steers = self.lock();
        if steers.waiting() {
            return false;
        }
        steers.closed = true;
        true
    }

    /// End the turn whatever is on its way, and name what never got there.
    pub(crate) fn abandon(&self) -> Vec<String> {
        let mut steers = self.lock();
        steers.closed = true;
        steers
            .messages
            .iter_mut()
            .filter(|(_, fate)| **fate == Fate::Waiting)
            .map(|(id, fate)| {
                *fate = Fate::Withdrawn;
                id.clone()
            })
            .collect()
    }

    /// Resolves once no message is on its way.
    pub(crate) async fn settled(&self) {
        while self.lock().waiting() {
            self.changed.notified().await;
        }
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct ChatSteerRequest {
    session_id: String,
    message: String,
    #[serde(default)]
    images: Vec<ImageInput>,
    /// Names the message in the turn's `steered` / `steer_withdrawn` events.
    client_input_id: String,
}

/// The turn's own stream says when the model has the message. One that is not
/// accepted was not sent: `reason` is `not_running` when there is no turn for it,
/// and otherwise `error` says why it was refused.
pub(crate) async fn chat_steer(
    State(state): State<AppState>,
    Json(req): Json<ChatSteerRequest>,
) -> impl IntoResponse {
    let images = req
        .images
        .into_iter()
        .map(|image| {
            let (media_type, data) = atomcode_capabilities::image_normalize::normalize_image_base64(
                &image.media_type,
                &image.data,
            );
            ImageContent { media_type, data }
        })
        .collect();
    let input = UserInput {
        text: req.message,
        images,
    };
    let sent = match state.active_chats.running_turn(&req.session_id).await {
        Some((handle, steers)) => steers.send(&handle, req.client_input_id, input).await,
        None => Err(SteerError::NotRunning),
    };
    Json(match sent {
        Ok(()) => serde_json::json!({ "accepted": true }),
        Err(SteerError::NotRunning) => {
            serde_json::json!({ "accepted": false, "reason": "not_running" })
        }
        Err(SteerError::Refused(error)) => {
            serde_json::json!({ "accepted": false, "reason": "refused", "error": error.to_string() })
        }
    })
}
