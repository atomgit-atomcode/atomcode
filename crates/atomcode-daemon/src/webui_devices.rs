//! Device grants belong to the current server's WebuiTokenStore. A grant is
//! never an owner token and must not be able to fetch or mint a sharing link.
use crate::{auth_token::token_from_request_headers, AppState};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(30 * 86400);
const LIMIT: usize = 32;

#[derive(Serialize)]
pub(crate) struct Device {
    id: String,
    name: &'static str,
    created: u64,
    expires: u64,
    #[serde(skip)]
    token: String,
    #[serde(skip)]
    deadline: Instant,
    #[serde(skip)]
    cancel: CancellationToken,
}

#[derive(Default)]
pub(crate) struct Devices(Vec<Device>);
impl Devices {
    pub(crate) fn clear(&mut self) {
        for device in self.0.drain(..) {
            device.cancel.cancel();
        }
    }
    fn prune(&mut self) {
        self.0.retain(|device| {
            if device.deadline > Instant::now() {
                return true;
            }
            device.cancel.cancel();
            false
        });
    }
    fn issue(&mut self, name: &'static str) -> Result<&Device, StatusCode> {
        self.prune();
        if self.0.len() >= LIMIT {
            return Err(StatusCode::CONFLICT);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.0.push(Device {
            id: Uuid::new_v4().simple().to_string(),
            name,
            created: now,
            expires: now + TTL.as_secs(),
            token: format!("dev1_{}", Uuid::new_v4().simple()),
            deadline: Instant::now() + TTL,
            cancel: CancellationToken::new(),
        });
        Ok(self.0.last().unwrap())
    }
    fn find(&mut self, token: &str) -> Option<&Device> {
        self.prune();
        self.0
            .iter()
            .find(|d| crate::auth_token::constant_time_eq(d.token.as_bytes(), token.as_bytes()))
    }
    fn revoke(&mut self, id: &str) -> bool {
        let Some(i) = self.0.iter().position(|d| d.id == id) else {
            return false;
        };
        self.0.swap_remove(i).cancel.cancel();
        true
    }
    pub(crate) fn authorize(&mut self, token: &str) -> Option<(CancellationToken, Instant)> {
        self.find(token).map(|d| (d.cancel.clone(), d.deadline))
    }
}

pub(crate) async fn enroll(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let token = token_from_request_headers(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    if !state.enforce_token || !state.webui_tokens.is_valid(&token) {
        return Err(StatusCode::FORBIDDEN);
    }
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let name = [
        "MicroMessenger",
        "iPhone",
        "iPad",
        "Android",
        "Windows",
        "Macintosh",
        "Linux",
    ]
    .into_iter()
    .find(|k| ua.contains(k))
    .unwrap_or("WebUI");
    // A display hint only. Different terminals may use the very same directory.
    let project: String = state
        .project
        .read()
        .await
        .working_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("WebUI")
        .chars()
        .filter(|c| !c.is_control())
        .take(32)
        .collect();
    let mut devices = state.webui_tokens.devices.lock().unwrap();
    let previous = headers
        .get("x-atomcode-previous-device")
        .and_then(|h| h.to_str().ok());
    let device = match previous.and_then(|token| devices.find(token)) {
        Some(existing) => existing,
        None => devices.issue(name)?,
    };
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({"token":device.token,"id":device.id,"expires":device.expires,"project":project})),
    )
        .into_response())
}

pub(crate) async fn list(State(state): State<AppState>) -> Response {
    if !state.enforce_token {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut devices = state.webui_tokens.devices.lock().unwrap();
    devices.prune();
    ([(header::CACHE_CONTROL, "no-store")], Json(&devices.0)).into_response()
}
pub(crate) async fn revoke(State(state): State<AppState>, Path(id): Path<String>) -> StatusCode {
    if !state.enforce_token {
        return StatusCode::FORBIDDEN;
    }
    if state.webui_tokens.devices.lock().unwrap().revoke(&id) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}
pub(crate) async fn forget(State(state): State<AppState>, headers: HeaderMap) -> StatusCode {
    let Some(token) = token_from_request_headers(&headers) else {
        return StatusCode::UNAUTHORIZED;
    };
    let mut devices = state.webui_tokens.devices.lock().unwrap();
    let Some(id) = devices.find(&token).map(|d| d.id.clone()) else {
        return StatusCode::FORBIDDEN;
    };
    devices.revoke(&id);
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_grants_expire_and_cancel_streams() {
        let mut devices = Devices::default();
        let first = devices.issue("test").unwrap();
        let (id, token) = (first.id.clone(), first.token.clone());
        let (cancel, _) = devices.authorize(&token).unwrap();
        let second = devices.issue("other").unwrap().token.clone();
        assert!(!serde_json::to_string(&devices.0).unwrap().contains(&token));
        assert!(devices.revoke(&id));
        assert!(cancel.is_cancelled());
        assert!(devices.authorize(&token).is_none());
        let (cancel, _) = devices.authorize(&second).unwrap();
        devices.0[0].deadline = Instant::now();
        assert!(devices.authorize(&second).is_none());
        assert!(cancel.is_cancelled());
    }
}
