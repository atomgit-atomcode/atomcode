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
    /// This window's own id. One session belongs to one window on the daemon,
    /// and a reconnect has to be recognisable as the same one — a fresh id per
    /// attempt would look like a second window and be refused.
    client_id: String,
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
                client_id: uuid::Uuid::new_v4().to_string(),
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
            client_id: uuid::Uuid::new_v4().to_string(),
        })
    }

    fn url(&self, path: &str) -> String {
        let mut url = format!("{}{}", self.base, path);
        let mut separator = if url.contains('?') { '&' } else { '?' };
        if let Some(session) = &self.session {
            url.push(separator);
            separator = '&';
            url.push_str("session_id=");
            url.push_str(&urlencode(session));
        }
        url.push(separator);
        url.push_str("client_id=");
        url.push_str(&urlencode(&self.client_id));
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
    // Two clients: the **stream** one has no timeout (an event stream is meant
    // to stay open), the **command** one has one. Without a timeout, a daemon
    // whose TCP connection is up but which no longer answers left every
    // command waiting forever — the screen showed nothing at all rather than
    // the failure this module promises to say out loud.
    let stream_client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| format!("http client: {error}"))?;
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|error| format!("http client: {error}"))?;
    let (events_tx, events_rx) = mpsc::unbounded_channel::<AgentEvent>();
    let (commands_tx, commands_rx) = mpsc::unbounded_channel::<AgentCommand>();

    {
        let client = stream_client.clone();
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
                            // An error frame is either the bare text an older
                            // daemon sends or the contract's own object; both are
                            // read here, so a version skew shows the message
                            // instead of dropping the frame on the floor.
                            if let Some(error) = value.get("error") {
                                let _ = events_tx.send(daemon_said(&error_text(error)));
                                return;
                            }
                            let Some(event) = value.get("event") else {
                                let _ = events_tx.send(daemon_said(
                                    "the daemon sent a frame with no event in it",
                                ));
                                return;
                            };
                            match serde_json::from_value::<AgentEvent>(event.clone()) {
                                Ok(event) => {
                                    let _ = events_tx.send(event);
                                }
                                // Dropping this quietly broke the module's own
                                // promise: a screen that stops hearing its
                                // runtime has to be told, not left silent.
                                Err(error) => {
                                    let _ = events_tx.send(daemon_said(&format!(
                                        "unreadable event from the daemon: {error}"
                                    )));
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
            match failed {
                // Nothing broke: the daemon shut the stream down. Still said on
                // the same channel — a screen must not go quiet about losing its
                // runtime — but under its own code, not as a fault.
                Ok(StreamEnd::Closed) => {
                    let _ = events_tx.send(daemon_said_code(
                        "daemon_closed",
                        "the daemon closed the event stream; the session is no longer live",
                    ));
                }
                Err(error) => {
                    let _ = events_tx.send(daemon_said(&error));
                }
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
                let outcome = async {
                    let response = request.send().await.map_err(|error| error.to_string())?;
                    let status = response.status();
                    let body: serde_json::Value = response
                        .json()
                        .await
                        .map_err(|error| format!("{status}: unreadable answer ({error})"))?;
                    if !status.is_success() {
                        let message = body
                            .get("error")
                            .map(error_text)
                            .unwrap_or_else(|| body.to_string());
                        return Err(format!("{status}: {message}"));
                    }
                    // The daemon answers what this command produced at once in
                    // the reply; the rest of the protocol arrives on the event
                    // stream. Dropping these left a remote screen waiting for an
                    // answer that had already been given.
                    Ok::<Vec<AgentEvent>, String>(
                        body.get("replies")
                            .and_then(|replies| replies.as_array())
                            .map(|replies| {
                                replies
                                    .iter()
                                    .filter_map(|reply| {
                                        serde_json::from_value::<AgentEvent>(reply.clone()).ok()
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    )
                }
                .await;
                match outcome {
                    Ok(replies) => {
                        for reply in replies {
                            let _ = events_tx.send(reply);
                        }
                    }
                    Err(error) => {
                        // The command never reached the runtime, so say so instead
                        // of letting the screen wait for a turn nobody asked for.
                        let _ = events_tx.send(daemon_said(&format!(
                            "the daemon did not take that command: {error}"
                        )));
                    }
                }
            }
        });
    }

    let control = Arc::new(RemoteControl {
        client,
        stream_client,
        target: target.clone(),
    });
    Ok(HostConnection {
        session: target.session.clone().unwrap_or_default(),
        commands: commands_tx,
        events: events_rx,
        control,
    })
}

/// The text of one `error` field from the daemon.
///
/// The wire spells it as `{"kind": …, "message": …}` (see `host_call`), and an
/// older daemon may still say a bare string. Both are read so a version skew
/// shows the message rather than a JSON blob.
fn error_text(error: &serde_json::Value) -> String {
    if let Some(text) = error.as_str() {
        return text.to_string();
    }
    if let Ok(host_error) = serde_json::from_value::<HostError>(error.clone()) {
        return format!("{host_error:?}");
    }
    let message = error.get("message").and_then(|m| m.as_str());
    let kind = error.get("kind").and_then(|k| k.as_str());
    match (kind, message) {
        (Some(kind), Some(message)) => format!("{kind}: {message}"),
        (Some(kind), None) => kind.to_string(),
        (None, Some(message)) => message.to_string(),
        (None, None) => error.to_string(),
    }
}

fn daemon_said(message: &str) -> AgentEvent {
    daemon_said_code("daemon_unreachable", message)
}

/// One failure line for the screen, under a code a reader can tell apart:
/// `daemon_unreachable` is a break, `daemon_closed` is a daemon that shut down
/// in the ordinary way.
fn daemon_said_code(code: &str, message: &str) -> AgentEvent {
    AgentEvent::Error {
        message: message.to_string(),
        http_status: None,
        code: Some(code.into()),
        retryable: None,
        retry_after_secs: None,
        ends_turn: false,
    }
}

struct RemoteControl {
    client: reqwest::Client,
    /// The client without a total timeout: a notice stream stays open for as
    /// long as the window does, and reusing the 30-second one killed it on the
    /// dot.
    stream_client: reqwest::Client,
    target: Target,
}

#[async_trait]
impl HostControl for RemoteControl {
    /// The session named on the command line, when `--attach` named one.
    ///
    /// An attach that named none has nothing to say until the daemon reports a
    /// session; answering with an empty string here is what turned "unknown"
    /// into a real (and blank) session name downstream.
    fn session_id(&self) -> Option<String> {
        self.target.session.clone()
    }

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
        if let Some(error) = value.get("error") {
            // The daemon sends the contract's own error; a remote screen gets the
            // same `Busy` / `NotFound` / `ProviderUnavailable` a local one does.
            // An older daemon may still send text, so fall back to the text.
            if let Ok(host_error) = serde_json::from_value::<HostError>(error.clone()) {
                return Err(host_error);
            }
            return Err(HostError::Failed {
                message: error_text(error),
            });
        }
        serde_json::from_value(value).map_err(|error| HostError::Failed {
            message: format!("daemon replied with something this build does not read: {error}"),
        })
    }

    fn subscribe(&self) -> mpsc::UnboundedReceiver<HostEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let client = self.stream_client.clone();
        let target = self.target.clone();
        let url = target.url("/host/host-events");
        tokio::spawn(async move {
            let failed = read_sse(&client, &url, target.token.as_deref(), |data| {
                if let Ok(event) = serde_json::from_str::<HostEvent>(data) {
                    let _ = tx.send(event);
                }
            })
            .await;
            match failed {
                // Notices are the secondary stream; a daemon that closed it is
                // not news the screen needs a line about.
                Ok(StreamEnd::Closed) => {
                    tracing::debug!("host notice stream closed by the daemon");
                }
                Err(error) => tracing::warn!(%error, "host notice stream broke"),
            }
        });
        rx
    }
}

/// How a stream ended.
enum StreamEnd {
    /// The daemon closed it: nothing broke, the session is simply no longer
    /// live over the wire.
    Closed,
}

/// The end of one SSE frame in the buffer, if a whole frame is in it.
///
/// A frame ends at a blank line. The length includes the blank line, so the
/// caller can drain it and keep what follows.
fn find_frame_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|end| end + 2)
}

/// Read one SSE stream, handing each event's data to `on_data`.

async fn read_sse(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    mut on_data: impl FnMut(&str),
) -> Result<StreamEnd, String> {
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
    // Bytes, not text: a chunk boundary has nothing to do with a character
    // boundary, and decoding each chunk on its own turned the tail of a
    // multi-byte character into U+FFFD — silently corrupting Chinese replies,
    // emoji, and anything else not ASCII. The bytes are decoded only once a
    // whole frame is in hand.
    let mut buffer: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| format!("event stream broke: {error}"))?;
        buffer.extend_from_slice(&chunk);
        while let Some(end) = find_frame_end(&buffer) {
            let block: Vec<u8> = buffer.drain(..end).collect();
            let frame = String::from_utf8_lossy(&block);
            let mut data = String::new();
            for line in frame.lines() {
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
    // The stream ended without an error: a daemon shutting down, not a broken
    // connection. Said as one, so a normal exit does not read like a fault.
    Ok(StreamEnd::Closed)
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
        let url = target.url("/host/events");
        // The session, and which window is asking for it: one session belongs to
        // one window on the daemon, and a reconnect has to be recognised.
        assert!(
            url.starts_with("http://127.0.0.1:4318/host/events?session_id=s1&client_id="),
            "{url}"
        );
        assert!(url.len() > "http://127.0.0.1:4318/host/events?session_id=s1&client_id=".len());
        // Without a session the client id still travels, as the only parameter.
        let bare = Target::resolve("http://127.0.0.1:4318", None).unwrap();
        assert!(bare.url("/host/command").contains("?client_id="));
    }

    #[test]
    fn neither_a_port_nor_an_url_is_refused() {
        assert!(Target::resolve("daemon", None).is_err());
    }
}
