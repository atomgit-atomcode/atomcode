//! `[network.model_proxy]` against local listeners standing in for proxies.
//! Its own binary with one test: the policy is process-wide.
#![cfg(feature = "provider")]

use atomcode_capabilities::provider::{OpenAiCompatConfig, OpenAiCompatProvider, RetryPolicy};
use atomcode_config::proxy::{
    apply_process_proxy_config, set_model_proxy, ModelProxyConfig, ProxyConfig, ProxyMode,
};
use atomcode_kernel::message::Message;
use atomcode_kernel::provider::{ChatOptions, LlmProvider};
use atomcode_kernel::stream::ProviderError;
use futures::StreamExt;
use std::time::Duration;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const SSE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\
data: [DONE]\n";

async fn listener() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(SSE, "text/event-stream"))
        .mount(&server)
        .await;
    server
}

async fn count(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

async fn ask(provider: &OpenAiCompatProvider) -> Result<(), ProviderError> {
    let mut stream = provider
        .chat_stream(&[Message::user("hi")], &[], &ChatOptions::default())
        .await?;
    while let Some(event) = stream.next().await {
        let _ = event;
    }
    Ok(())
}

fn at(address: &str) -> ModelProxyConfig {
    ModelProxyConfig {
        all: Some(address.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn model_requests_take_their_own_route_and_nothing_else_does() {
    let (general, first, second) = (listener().await, listener().await, listener().await);
    apply_process_proxy_config(&ProxyConfig {
        mode: ProxyMode::DefaultProxy,
        http: Some(general.uri()),
        ..Default::default()
    });
    // A name only a proxy can answer for: a direct attempt cannot succeed.
    let mut cfg = OpenAiCompatConfig::new("test-key", "http://model.invalid/v1", "m");
    cfg.retry = RetryPolicy {
        max_attempts: 1,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
    };
    let provider = OpenAiCompatProvider::new(cfg).unwrap();

    // Unset, or set to inherit: the network proxy, as before.
    ask(&provider).await.unwrap();
    set_model_proxy(&ModelProxyConfig::default());
    ask(&provider).await.unwrap();
    assert_eq!(count(&general).await, 2);

    // The same live client moves on its next request, each time it changes.
    set_model_proxy(&at(&first.uri()));
    ask(&provider).await.unwrap();
    set_model_proxy(&at(&second.uri()));
    ask(&provider).await.unwrap();
    assert_eq!(
        (
            count(&general).await,
            count(&first).await,
            count(&second).await
        ),
        (2, 1, 1)
    );

    // What child processes inherit is the network proxy, never the model's.
    for (key, value) in std::env::vars() {
        assert!(
            !value.contains(&first.uri()) && !value.contains(&second.uri()),
            "{key} carries the model proxy"
        );
    }
    assert_eq!(std::env::var("HTTP_PROXY").unwrap(), general.uri());

    // A proxy nobody answers at is named, without its account, and the request
    // does not fall back to another route.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    set_model_proxy(&at(&format!("http://me:secret@127.0.0.1:{port}")));
    let error = ask(&provider).await.unwrap_err().message;
    assert!(
        error.contains(&format!("model proxy http://***@127.0.0.1:{port}")),
        "{error}"
    );
    assert!(!error.contains("secret"), "{error}");

    // One that cannot be used at all is refused before anything is sent.
    set_model_proxy(&at("socks5://127.0.0.1:1"));
    let error = ask(&provider).await.unwrap_err();
    assert!(error.message.starts_with("model proxy misconfigured: "));
    assert!(!error.retryable);
    assert_eq!(count(&general).await, 2, "no silent fallback");
}
