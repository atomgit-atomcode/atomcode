#![cfg(feature = "provider")]
//! Issue #638: behind a company proxy that signs TLS with its own authority,
//! `ATOMCODE_CA_BUNDLE` has to reach every client, not only one model protocol.

use atomcode_capabilities::provider::{
    discovery, AnthropicConfig, AnthropicProvider, OllamaConfig, OllamaProvider,
    OpenAiCompatConfig, OpenAiCompatProvider, ResponsesProvider,
};
use atomcode_kernel::message::Message;
use atomcode_kernel::provider::{ChatOptions, LlmProvider};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::ServerConfig;

const TLS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls");

/// Before any test: the roots are read once per process. The system's own file
/// is broken here, which must neither stop a client nor hide the bundle.
#[ctor::ctor]
fn environment() {
    atomcode_kernel::test_support::isolate_home();
    std::env::set_var("SSL_CERT_FILE", format!("{TLS}/broken.pem"));
    std::env::set_var("ATOMCODE_CA_BUNDLE", format!("{TLS}/ca.pem"));
    std::env::set_var("NO_PROXY", "localhost");
}

/// An HTTPS server that answers every request with `400`, and the request lines
/// it got: a client that does not trust it never sends one.
async fn server() -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let provider = tokio_rustls::rustls::crypto::ring::default_provider();
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_file(format!("{TLS}/server.pem")).unwrap()],
            PrivateKeyDer::from_pem_file(format!("{TLS}/server.key")).unwrap(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let (seen, requests) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let Ok(mut tls) = acceptor.accept(socket).await else {
                continue;
            };
            let mut bytes = vec![0; 64 * 1024];
            let read = tls.read(&mut bytes).await.unwrap_or(0);
            let text = String::from_utf8_lossy(&bytes[..read]).into_owned();
            let _ = seen.send(text.lines().next().unwrap_or_default().to_owned());
            let _ = tls
                .write_all(
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            let _ = tls.shutdown().await;
        }
    });
    (url, requests)
}

#[track_caller]
fn assert_asked(
    requests: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    path: &str,
    who: &str,
) {
    let line = requests.try_recv().unwrap_or_default();
    assert!(line.contains(path), "{who} did not get through: {line:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_chat_protocol_trusts_the_bundle() {
    for (wire, path) in [
        ("openai", "/chat/completions"),
        ("responses", "/responses"),
        ("anthropic", "/v1/messages"),
        ("ollama", "/api/chat"),
    ] {
        let (url, mut requests) = server().await;
        let provider: Box<dyn LlmProvider> = match wire {
            "anthropic" => {
                Box::new(AnthropicProvider::new(AnthropicConfig::new("k", url, "m")).unwrap())
            }
            "ollama" => Box::new(OllamaProvider::new(OllamaConfig::new(url, "m")).unwrap()),
            "responses" => {
                Box::new(ResponsesProvider::new(OpenAiCompatConfig::new("k", url, "m")).unwrap())
            }
            _ => {
                Box::new(OpenAiCompatProvider::new(OpenAiCompatConfig::new("k", url, "m")).unwrap())
            }
        };
        // An untrusted certificate is retried for a minute; the answer here is a
        // plain 400, so a client that gets through is done at once.
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            provider.chat_stream(&[Message::user("hi")], &[], &ChatOptions::default()),
        )
        .await;
        assert_asked(&mut requests, path, wire);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_model_list_trusts_the_bundle() {
    let (url, mut requests) = server().await;
    let _ = discovery::fetch_discovery_body(
        format!("{url}/v1/models").parse().unwrap(),
        "openai",
        &Default::default(),
        Duration::from_secs(5),
    )
    .await;
    assert_asked(&mut requests, "/v1/models", "model list");
}

/// Login and CodingPlan share this client.
#[tokio::test(flavor = "multi_thread")]
async fn login_trusts_the_bundle() {
    let (url, mut requests) = server().await;
    tokio::task::spawn_blocking(move || {
        let client = atomcode_auth::http::BrokerClient::new(false).unwrap();
        let _ = client.send(|http| http.get(format!("{url}/auth/login")));
    })
    .await
    .unwrap();
    assert_asked(&mut requests, "/auth/login", "login");
}

#[cfg(feature = "mcp")]
#[tokio::test(flavor = "multi_thread")]
async fn a_remote_mcp_server_is_reached_through_the_bundle() {
    use atomcode_capabilities::mcp::{transport_http::HttpClient, McpClient, McpTokenStore};
    let (url, mut requests) = server().await;
    let mut client = HttpClient::new(
        "corp".into(),
        format!("{url}/mcp"),
        Default::default(),
        None,
        Some(5_000),
        McpTokenStore::new("/nonexistent/mcp_auth.toml".into()),
    );
    let _ = client.initialize().await;
    assert_asked(&mut requests, "/mcp", "MCP");
}
