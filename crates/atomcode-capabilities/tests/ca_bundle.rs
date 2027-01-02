#![cfg(feature = "provider")]
//! Issue #638: behind a company proxy that signs TLS with its own authority,
//! `ATOMCODE_CA_BUNDLE` has to reach every client, not only one model protocol.

use atomcode_capabilities::provider::{
    discovery, AnthropicConfig, AnthropicProvider, OllamaConfig, OllamaProvider,
    OpenAiCompatConfig, OpenAiCompatProvider, ResponsesProvider,
};
use atomcode_kernel::message::Message;
use atomcode_kernel::provider::{ChatOptions, LlmProvider, RequestRecoveryBudget};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::ServerConfig;

const TLS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls");

/// Before any test. The system's own file is broken here, which must neither
/// stop a client nor hide the bundle.
#[ctor::ctor]
fn environment() {
    atomcode_kernel::test_support::isolate_home();
    std::env::set_var("SSL_CERT_FILE", home(SYSTEM));
    std::env::set_var("ATOMCODE_CA_BUNDLE", home(BUNDLE));
    std::env::set_var("NO_PROXY", "localhost,127.0.0.1");
    install("broken.pem", SYSTEM);
    install("ca.pem", BUNDLE);
}

/// What `ATOMCODE_CA_BUNDLE` points at, and what stands for the system store.
const BUNDLE: &str = "corp.pem";
const SYSTEM: &str = "system.pem";

fn home(name: &str) -> std::path::PathBuf {
    std::path::Path::new(&std::env::var_os("ATOMCODE_HOME").unwrap()).join(name)
}

fn install(fixture: &str, name: &str) {
    std::fs::copy(format!("{TLS}/{fixture}"), home(name)).unwrap();
}

const REFUSED: &str = "the client refused the certificate";

/// An HTTPS server that answers every request with `400`, and what each
/// connection brought: a request line, or [`REFUSED`].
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
                let _ = seen.send(REFUSED.to_owned());
                continue;
            };
            let mut bytes = vec![0; 64 * 1024];
            let read = tls.read(&mut bytes).await.unwrap_or(0);
            // Windows looks at the certificate once the handshake is over.
            if read == 0 {
                let _ = seen.send(REFUSED.to_owned());
                continue;
            }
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

const WIRES: [(&str, &str); 4] = [
    ("openai", "/chat/completions"),
    ("responses", "/responses"),
    ("anthropic", "/v1/messages"),
    ("ollama", "/api/chat"),
];

fn provider(wire: &str, url: String) -> Box<dyn LlmProvider> {
    match wire {
        "anthropic" => {
            Box::new(AnthropicProvider::new(AnthropicConfig::new("k", url, "m")).unwrap())
        }
        "ollama" => Box::new(OllamaProvider::new(OllamaConfig::new(url, "m")).unwrap()),
        "responses" => {
            Box::new(ResponsesProvider::new(OpenAiCompatConfig::new("k", url, "m")).unwrap())
        }
        _ => Box::new(OpenAiCompatProvider::new(OpenAiCompatConfig::new("k", url, "m")).unwrap()),
    }
}

/// How a chat request ends. The server answers none, so always in an error.
/// Sent the way the agent does, which leaves every later try to the caller.
async fn chat_error(provider: &dyn LlmProvider) -> atomcode_kernel::stream::ProviderError {
    let budget = RequestRecoveryBudget::new(6, Duration::from_secs(300));
    budget.try_attempt().unwrap();
    let options = ChatOptions {
        request_recovery: Some(budget),
        ..Default::default()
    };
    match provider
        .chat_stream(&[Message::user("hi")], &[], &options)
        .await
    {
        Err(error) => error,
        Ok(_) => panic!("there is no reply to stream"),
    }
}

async fn assert_refused(
    requests: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    times: usize,
    who: &str,
) {
    for _ in 0..times {
        assert_eq!(requests.recv().await.as_deref(), Some(REFUSED), "{who}");
    }
    assert!(requests.try_recv().is_err(), "{who}: one too many");
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(bundle)]
async fn every_chat_protocol_trusts_the_bundle() {
    for (wire, path) in WIRES {
        let (url, mut requests) = server().await;
        chat_error(&*provider(wire, url)).await;
        assert_asked(&mut requests, path, wire);
    }
}

/// The certificate is for `localhost`, so at `127.0.0.1` it is refused. Five
/// retries used to keep the advice from the person for over a minute.
///
/// The session title is asked for next to the first message, by the same client:
/// one must not use up the second try of the other.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(bundle)]
async fn each_request_is_tried_once_more_and_then_said() {
    for (wire, _) in WIRES {
        let (url, mut requests) = server().await;
        let provider = provider(wire, url.replace("localhost", "127.0.0.1"));
        let said = |error: atomcode_kernel::stream::ProviderError| {
            assert!(!error.retryable, "{wire}: {}", error.message);
            assert!(error.message.contains("certificate"), "{}", error.message);
        };
        said(chat_error(&*provider).await);
        assert_refused(&mut requests, 2, wire).await;
        let (title, message) = tokio::join!(chat_error(&*provider), chat_error(&*provider));
        said(title);
        said(message);
        assert_refused(&mut requests, 4, wire).await;
    }
}

/// As with a stopped VPN proxy: nothing to restart, nothing to send again.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial(bundle)]
async fn a_certificate_installed_meanwhile_is_found() {
    install("broken.pem", BUNDLE);
    // Windows asks its store itself, which a test must not change.
    let places: &[&str] = if cfg!(windows) {
        &[BUNDLE]
    } else {
        &[BUNDLE, SYSTEM]
    };
    for place in places {
        for (wire, path) in WIRES {
            let (url, mut requests) = server().await;
            let provider = provider(wire, url);
            chat_error(&*provider).await;
            assert_refused(&mut requests, 2, wire).await;
            install("ca.pem", place);
            chat_error(&*provider).await;
            assert_eq!(requests.recv().await.as_deref(), Some(REFUSED), "{wire}");
            assert_asked(&mut requests, path, &format!("{wire} {place}"));
            install("broken.pem", place);
            // The next client must not find this one's certificate.
            atomcode_config::tls::reread_system_roots();
        }
    }
    install("ca.pem", BUNDLE);
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(bundle)]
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
#[serial_test::parallel(bundle)]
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
#[serial_test::parallel(bundle)]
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
