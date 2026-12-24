//! Request-local routes: follow-system mode, and the model proxy when one is set. No persisted or process-env writes.

use atomcode_config::proxy::ProxyConfig;
use atomcode_kernel::stream::ProviderError;
use std::time::Duration;

const REFRESH_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) async fn for_request() -> Result<Option<ProxyConfig>, ProviderError> {
    let mut task = tokio::task::spawn_blocking(refresh);
    let result = refresh_with_deadline(async {
        (&mut task).await.map_err(|_| ProviderError {
            message: "proxy refresh failed".into(),
            ..Default::default()
        })?
    })
    .await;
    if result.is_err() {
        // Abort work still queued on the blocking pool. Running work is bounded
        // separately (the OS query and each local TCP probe have deadlines).
        task.abort();
    }
    result
}

async fn refresh_with_deadline(
    work: impl std::future::Future<Output = Result<Option<ProxyConfig>, ProviderError>>,
) -> Result<Option<ProxyConfig>, ProviderError> {
    tokio::time::timeout(REFRESH_TIMEOUT, work)
        .await
        .map_err(|_| ProviderError {
            retryable: true,
            message: "system proxy refresh timed out".into(),
            ..Default::default()
        })?
}

/// Run on the blocking pool: OS resolution may launch scutil, and TCP probes
/// must never block the agent executor or its cancellation path.
fn refresh() -> Result<Option<ProxyConfig>, ProviderError> {
    atomcode_config::proxy::refreshed_model_config()
        .map_err(|error| proxy_refresh_error(error.as_ref()))
}

fn proxy_refresh_error(error: &(dyn std::error::Error + 'static)) -> ProviderError {
    if let Some(why) = error.downcast_ref::<atomcode_config::proxy::ModelProxyError>() {
        return ProviderError {
            code: Some("model_proxy_misconfigured".into()),
            message: format!("model proxy misconfigured: {why}"),
            ..Default::default()
        };
    }
    let reason = error.downcast_ref::<atomcode_config::system_proxy::ProxyReadError>();
    // Only the classified leaf error is safe to display. Never echo an unknown
    // source error: it may include proxy URLs or credentials.
    let detail = reason
        .map(ToString::to_string)
        .unwrap_or_else(|| "OS proxy query failed".into());
    ProviderError {
        retryable: reason.is_some_and(|why| why.is_retryable()),
        code: Some("system_proxy_refresh_failed".into()),
        message: format!("could not refresh system proxy settings: {detail}. Check system proxy settings or use /proxy to configure the intended proxy mode."),
        ..Default::default()
    }
}

/// Disable reqwest's cached ambient/system detection, then install only this
/// request policy. An empty snapshot really means direct, even if HTTPS_PROXY
/// still points at the stopped VPN. Keep the user's bypass list for both schemes.
pub(super) fn apply(
    builder: reqwest::ClientBuilder,
    cfg: Option<&ProxyConfig>,
) -> Result<reqwest::ClientBuilder, ProviderError> {
    let Some(cfg) = cfg else {
        return Ok(builder);
    };
    let mut builder = builder.no_proxy();
    for (https, raw) in [(false, &cfg.http), (true, &cfg.https)] {
        let Some(raw) = raw else { continue };
        let proxy = if https {
            reqwest::Proxy::https(raw)
        } else {
            reqwest::Proxy::http(raw)
        }
        .map_err(|_| ProviderError {
            // Proxy URLs can carry credentials; never include the source error.
            message: "invalid proxy configuration".into(),
            ..Default::default()
        })?
        .no_proxy(reqwest::NoProxy::from_string(
            cfg.no_proxy.as_deref().unwrap_or_default(),
        ));
        builder = builder.proxy(proxy);
    }
    Ok(builder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn auto_proxy_refresh_timeout_is_retryable_and_never_means_direct() {
        let started = tokio::time::Instant::now();
        let error = refresh_with_deadline(std::future::pending())
            .await
            .unwrap_err();
        assert!(error.retryable);
        assert!(error.message.contains("timed out"));
        assert_eq!(started.elapsed(), REFRESH_TIMEOUT);
    }

    #[test]
    fn classified_proxy_errors_keep_safe_details_and_stop_permanent_retries() {
        use atomcode_config::system_proxy::{ProxyReadError, ProxySetting};
        let source =
            ProxyReadError::from_io(ProxySetting::ProxyEnable, io::Error::from_raw_os_error(222));
        let error = proxy_refresh_error(&source);
        assert!(!error.retryable);
        assert_eq!(error.code.as_deref(), Some("system_proxy_refresh_failed"));
        assert!(error.message.contains("ProxyEnable"));
        assert!(error.message.contains("OS error 222"));
        assert!(error.message.contains("/proxy"));
        let source = io::Error::new(
            io::ErrorKind::Other,
            "http://user:secret@private.example:7890",
        );
        let error = proxy_refresh_error(&source);
        assert!(!error.retryable);
        assert!(!error.message.contains("secret"));
        assert!(!error.message.contains("private.example"));
    }
}
