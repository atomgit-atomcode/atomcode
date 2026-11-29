//! A front end attached to a daemon instead of a runtime in this process.
//!
//! `atomcode --attach <port|url>` builds the same [`HostConnection`] a terminal
//! host builds locally, with the daemon behind its three channels:
//!
//! | direction | carries | transport |
//! |---|---|---|
//! | down | `AgentEvent` — the runtime's events, translated by the host adapter in the daemon | SSE `/host/events` |
//! | down | `HostEvent` — the host's own notifications | SSE `/host/host-events` |
//! | up | `AgentCommand` | POST `/host/command` |
//! | up | `HostCommand` → `HostReply` | POST `/host/host-command` |
//!
//! The screen is unchanged. It speaks `HostControl` and reads `AgentEvent`, and
//! neither tells it whether the runtime lives here or in another process
//! (`docs/plans/2026-11-28-multi-instance-memory.md`, 第四片).
//!
//! **No silent fallback.** A daemon that cannot be reached refuses the launch;
//! this never quietly starts a second runtime on a session the daemon owns —
//! two runtimes appending to one log would break its sequence. A stream that
//! dies says so as an `AgentEvent::Error` on the channel the screen already
//! listens to, so the failure is visible instead of looking like a quiet turn.

use std::sync::Arc;

use async_trait::async_trait;
use atomcode_host_api::{
    HostCommand, HostConnection, HostControl, HostError, HostEvent, HostReply,
};
use atomcode_kernel::event::{AgentCommand, AgentEvent};
use futures::StreamExt;
use tokio::sync::mpsc;

/// Where to attach, and as whom.
#[derive(Clone, Debug)]
pub struct Target {
    base: String,
    token: Option<String>,
    session: Option<String>,
}

impl Target {
    /// `--attach 4318` (a port on this machine) or `--attach http://host:port`.
    ///
    /// A port is the daemon's own: its token is in `daemon-<port>.json`, the file
    /// the daemon writes for the editors and this launcher reads the same way.
    pub fn resolve(value: &str, session: Option<String>) -> Result<Self, String> {
        let value = value.trim();
        if value.is_empty() {
            return Err("--attach needs a port or a URL".into());
        }
        if let Ok(port) = value.parse::<u16>() {
            let path = atomcode_daemon::daemon_token_file::token_file_path(port);
            let body = std::fs::read_to_string(&path).map_err(|error| {
                format!(
                    "no daemon at port {port}: {} is unreadable ({error}); start one with `atomcode serve`",
                    path.display()
                )
            })?;
            let value: serde_json::Value = serde_json::from_str(&body).map_err(|error| {
                format!("{} is not a daemon token file: {error}", path.display())
            })?;
            let token = value
                .get("token")
                .and_then(|token| token.as_str())
                .filter(|token| !token.is_empty())
                .map(str::to_string);
            return Ok(Self {
                base: format!("http://127.0.0.1:{port}"),
                token,
                session,
            });
        }
        if !value.starts_with("http://") && !value.starts_with("https://") {
            return Err(format!(
                "--attach wants a port or an http(s) URL, not {value:?}"
            ));
        }
        Ok(Self {
            base: value.trim_end_matches('/').to_string(),
            token: std::env::var("ATOMCODE_DAEMON_TOKEN")
                .ok()
                .filter(|t| !t.is_empty()),
            session,
        })
    }

    fn url(&self, path: &str) -> String {
        let mut url = format!("{}{}", self.base, path);
        if let Some(session) = &self.session {
            url.push_str(if url.contains('?') { "&" } else { "?" });
            url.push_str("session_id=");
            url.push_str(&urlencode(session));
        }
        url
    }
}

fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// Connect to `target` and hand back the same connection shape a local host
/// produces.
pub fn attach(target: &Target) -> Result<HostConnection, String> {
    let client = reqwest::Client::builder()
        .build()
        .map_err(|error| format!("http client: {error}"))?;
    let (events_tx, events_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let (commands_tx, commands_rx) = mpsc::unbounded_channel::<AgentCommand>();

    {
        let client = client.clone();
        let target = target.clone();
        let events_tx = events_tx.clone();
        tokio::spawn(async move {
            let url = target.url("/host/events");
            let failed =
                read_sse(
                    &client,
                    &url,
                    target.token.as_deref(),
                    |data| match serde_json::from_str::<serde_json::Value>(data) {
                        Ok(value) => {
                            if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
                                let _ = events_tx.send(daemon_said(error));
                                return;
                            }
                            if let Some(event) = value.get("event") {
                                if let Ok(event) =
                                    serde_json::from_value::<AgentEvent>(event.clone())
                                {
                                    let _ = events_tx.send(event);
                                }
                            }
                        }
                        Err(error) => {
                            let _ = events_tx.send(daemon_said(&format!(
                                "unreadable event from the daemon: {error}"
                            )));
                        }
                    },
                )
                .await;
            if let Err(error) = failed {
                let _ = events_tx.send(daemon_said(&error));
            }
        });
    }

    {
        let client = client.clone();
        let target = target.clone();
        tokio::spawn(async move {
            let mut commands_rx = commands_rx;
            while let Some(command) = commands_rx.recv().await {
                let url = target.url("/host/command");
                let body = serde_json::json!({ "command": command });
                let mut request = client.post(&url).json(&body);
                if let Some(token) = target.token.as_deref() {
                    request = request.bearer_auth(token);
                }
                if let Err(error) = async {
                    let response = request.send().await.map_err(|error| error.to_string())?;
                    if !response.status().is_success() {
                        let status = response.status();
                        let body = response.text().await.unwrap_or_default();
                        return Err(format!("{status}: {body}"));
                    }
                    Ok::<(), String>(())
                }
                .await
                {
                    // The command never reached the runtime, so say so instead of
                    // letting the screen wait for a turn that was never asked for.
                    let _ = events_tx.send(daemon_said(&format!(
                        "the daemon did not take that command: {error}"
                    )));
                }
            }
        });
    }

    let control = Arc::new(RemoteControl {
        client,
        target: target.clone(),
    });
    Ok(HostConnection {
        session: target.session.clone().unwrap_or_default(),
        commands: commands_tx,
        events: events_rx,
        control,
    })
}

fn daemon_said(message: &str) -> AgentEvent {
    AgentEvent::Error {
        message: message.to_string(),
        http_status: None,
        code: Some("daemon_unreachable".into()),
        retryable: None,
        retry_after_secs: None,
        ends_turn: false,
    }
}

struct RemoteControl {
    client: reqwest::Client,
    target: Target,
}

#[async_trait]
impl HostControl for RemoteControl {
    async fn call(&self, command: HostCommand) -> Result<HostReply, HostError> {
        let url = self.target.url("/host/host-command");
        let body = serde_json::json!({ "command": command });
        let mut request = self.client.post(&url).json(&body);
        if let Some(token) = self.target.token.as_deref() {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|error| HostError::Failed {
            message: format!("daemon unreachable at {}: {error}", self.target.base),
        })?;
        let status = response.status();
        let value: serde_json::Value =
            response.json().await.map_err(|error| HostError::Failed {
                message: format!("daemon answered {status} with something unreadable: {error}"),
            })?;
        if let Some(error) = value.get("error").and_then(|error| error.as_str()) {
            return Err(HostError::Failed {
                message: error.to_string(),
            });
        }
        serde_json::from_value(value).map_err(|error| HostError::Failed {
            message: format!("daemon replied with something this build does not read: {error}"),
        })
    }

    fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let client = self.client.clone();
        let target = self.target.clone();
        let url = target.url("/host/host-events");
        tokio::spawn(async move {
            let failed = read_sse(&client, &url, target.token.as_deref(), |data| {
                if let Ok(event) = serde_json::from_str::<HostEvent>(data) {
                    let _ = tx.send(event);
                }
            })
            .await;
            if let Err(error) = failed {
                tracing::warn!(%error, "host notice stream ended");
            }
        });
        rx
    }
}

/// Read one SSE stream, handing each event's data to `on_data`.
async fn read_sse(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    mut on_data: impl FnMut(&str),
) -> Result<(), String> {
    let mut request = client.get(url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("daemon unreachable at {url}: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "daemon refused the event stream: {} at {url}",
            response.status()
        ));
    }
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| format!("event stream broke: {error}"))?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(end) = buffer.find("\n\n") {
            let block: String = buffer.drain(..end + 2).collect();
            let mut data = String::new();
            for line in block.lines() {
                if let Some(rest) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(rest.trim_start());
                }
            }
            if !data.is_empty() && data != "ping" {
                on_data(&data);
            }
        }
    }
    Err("the daemon's event stream closed; reconnect with --attach".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No daemon, no local runtime: the screen must be told, not quietly given a
    /// runtime of its own — two runtimes appending to one log would break it.
    #[tokio::test]
    async fn a_daemon_that_is_not_there_says_so_instead_of_starting_a_runtime() {
        // Reserve a port and drop the listener: nothing is listening there.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a probe port");
        let port = listener.local_addr().expect("probe address").port();
        drop(listener);

        let target = Target::resolve(&format!("http://127.0.0.1:{port}"), None)
            .expect("a URL is taken as given");
        let connection = attach(&target).expect("attaching itself does not block");
        let mut events = connection.events;
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
            .await
            .expect("the stream must report within ten seconds")
            .expect("the stream must say something");
        match event {
            AgentEvent::Error { message, code, .. } => {
                assert_eq!(
                    code.as_deref(),
                    Some("daemon_unreachable"),
                    "the failure is named as a daemon failure: {message}"
                );
                assert!(
                    message.contains(&port.to_string()) || message.contains("unreachable"),
                    "the message says what could not be reached: {message}"
                );
            }
            other => panic!("expected an explicit error, got {other:?}"),
        }
    }

    #[test]
    fn a_bare_port_means_the_daemons_own_token_file() {
        let target = Target::resolve("65535", None).unwrap_err();
        assert!(target.contains("no daemon at port 65535"), "{target}");
    }

    #[test]
    fn an_url_is_taken_as_given() {
        let target = Target::resolve("http://127.0.0.1:4318/", Some("s1".into())).unwrap();
        assert_eq!(target.base, "http://127.0.0.1:4318");
        assert_eq!(
            target.url("/host/events"),
            "http://127.0.0.1:4318/host/events?session_id=s1"
        );
    }

    #[test]
    fn neither_a_port_nor_an_url_is_refused() {
        assert!(Target::resolve("daemon", None).is_err());
    }
}
