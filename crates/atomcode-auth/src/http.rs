//! Blocking transport shared by OAuth and CodingPlan. Resolve routes off the
//! async executor and never persist temporary direct access.
use anyhow::{Context, Result};
use atomcode_config::i18n::{t, Msg};
use atomcode_config::proxy::{self, ProxyConfig, ProxyMode};
use reqwest::blocking::{Client, ClientBuilder};
use std::time::Duration;

fn route() -> Result<Option<ProxyConfig>> {
    proxy::ensure_runtime_initialized();
    if std::env::var(proxy::MODE_ENV).as_deref() == Ok(ProxyMode::NoProxy.as_str()) {
        return Ok(Some(ProxyConfig {
            mode: ProxyMode::NoProxy,
            ..Default::default()
        }));
    }
    // Fixed proxies keep the original process policy, including ALL_PROXY.
    proxy::refreshed_follow_system_config()
        .context(t(Msg::AuthRefreshSystemProxySettingsCheckProxy))
}

fn apply(builder: ClientBuilder, cfg: Option<&ProxyConfig>) -> Result<ClientBuilder> {
    let Some(cfg) = cfg else { return Ok(builder) };
    // Never let reqwest restore a refused listener from HTTPS_PROXY.
    let mut builder = builder.no_proxy();
    for (https, raw) in [(false, &cfg.http), (true, &cfg.https)] {
        let Some(raw) = raw else { continue };
        let proxy = if https {
            reqwest::Proxy::https(raw)
        } else {
            reqwest::Proxy::http(raw)
        }
        .map_err(|_| anyhow::anyhow!(t(Msg::AuthInvalidProxyConfigurationCheckProxy)))?
        .no_proxy(reqwest::NoProxy::from_string(
            cfg.no_proxy.as_deref().unwrap_or_default(),
        ));
        builder = builder.proxy(proxy);
    }
    Ok(builder)
}

fn build(cfg: Option<&ProxyConfig>, tls12: bool) -> Result<Client> {
    let mut builder = apply(
        crate::trust::apply_blocking(crate::dns::apply_blocking(Client::builder())),
        cfg,
    )?;
    if tls12 {
        builder = builder.max_tls_version(reqwest::tls::Version::TLS_1_2);
    }
    builder
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .user_agent(crate::ATOMCODE_USER_AGENT)
        .build()
        .context(t(Msg::AuthFailedBuildHttpClient))
}

/// Reuse the connection pool while its route and TLS policy still match.
/// Never reuse an old direct client if a later proxy lookup fails.
#[derive(Clone)]
pub struct BrokerClient {
    route: Option<ProxyConfig>,
    tls12: bool,
    client: Client,
}

impl BrokerClient {
    pub fn new(tls12: bool) -> Result<Self> {
        let route = route()?;
        Ok(Self {
            client: build(route.as_ref(), tls12)?,
            route,
            tls12,
        })
    }

    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    pub fn for_request(&self, tls12: bool) -> Result<Self> {
        let current = route()?;
        if current == self.route && tls12 == self.tls12 {
            Ok(self.clone())
        } else {
            Ok(Self {
                client: build(current.as_ref(), tls12)?,
                route: current,
                tls12,
            })
        }
    }

    /// A short probe can time out before Windows reports WSAECONNREFUSED.
    /// Only retry if CONNECT failed before reaching the original HTTPS origin.
    /// Never replay a redirected request, a timeout, or a proxy HTTP rejection.
    pub fn send(
        &self,
        request: impl FnOnce(&Client) -> reqwest::blocking::RequestBuilder,
    ) -> reqwest::Result<reqwest::blocking::Response> {
        self.send_with_route(request(&self.client).build()?, route)
    }

    fn send_with_route(
        &self,
        request: reqwest::blocking::Request,
        refresh: impl FnOnce() -> Result<Option<ProxyConfig>>,
    ) -> reqwest::Result<reqwest::blocking::Response> {
        let Some(cfg) = self.route.as_ref().filter(|cfg| {
            cfg.mode == ProxyMode::FollowSystem
                && request.url().scheme() == "https"
                && cfg.https.as_deref().is_some_and(proxy::is_loopback_proxy)
        }) else {
            return self.client.execute(request);
        };
        let Some(retry) = request.try_clone() else {
            return self.client.execute(request);
        };
        match self.client.execute(request) {
            Err(error) if error.url() == Some(retry.url()) && proxy_refused(&error) => {
                // Re-read the policy so a switch to a pinned/remote route wins.
                let Ok(Some(mut fresh)) = refresh() else {
                    return Err(error);
                };
                if fresh.mode != ProxyMode::FollowSystem
                    || (fresh.https.is_some() && fresh.https != cfg.https)
                {
                    return Err(error);
                }
                fresh.https = None;
                let Ok(direct) = build(Some(&fresh), self.tls12) else {
                    return Err(error);
                };
                direct.execute(retry)
            }
            result => result,
        }
    }
}

fn refused(error: &reqwest::Error) -> bool {
    std::iter::successors(std::error::Error::source(error), |cause| cause.source()).any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::ConnectionRefused)
    })
}

pub(crate) fn proxy_refused(error: &reqwest::Error) -> bool {
    // hyper-util's CONNECT error is private. Require both the tunnel stage
    // and a typed TCP refusal; a refused direct origin is not a proxy error.
    error.is_connect()
        && !error.is_timeout()
        && refused(error)
        && std::iter::successors(std::error::Error::source(error), |cause| cause.source()).any(
            |cause| cause.to_string() == "tunnel error: failed to create underlying connection",
        )
}

/// A refused TCP connection cannot have reached a TLS handshake.
pub fn warrants_tls_retry(error: &reqwest::Error) -> bool {
    error.is_connect() && !error.is_timeout() && !refused(error)
}

#[cfg(test)]
impl BrokerClient {
    pub(crate) fn direct_for_test() -> Self {
        let route = Some(ProxyConfig {
            mode: ProxyMode::NoProxy,
            ..Default::default()
        });
        Self {
            client: build(route.as_ref(), false).unwrap(),
            route,
            tls12: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn refused_connect_tunnel_is_not_a_tls_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let client = Client::builder()
            .no_proxy()
            .proxy(reqwest::Proxy::https(format!("http://{addr}")).unwrap())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let error = client.get("https://example.invalid/").send().unwrap_err();
        assert!(proxy_refused(&error), "{error:?}");
        assert!(!warrants_tls_retry(&error));
        let direct = client.get(format!("http://{addr}/")).send().unwrap_err();
        assert!(!proxy_refused(&direct));
        assert!(!warrants_tls_retry(&direct));
    }

    #[test]
    fn late_refusal_retries_direct_only_while_following_the_same_local_proxy() {
        // Simulate a listener that died after the preflight probe. Both ports
        // refuse connections, so the tunnel stage identifies which route ran.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = ProxyConfig {
            mode: ProxyMode::FollowSystem,
            https: Some(format!("http://{addr}")),
            ..Default::default()
        };
        let broker = BrokerClient {
            client: build(Some(&cfg), false).unwrap(),
            route: Some(cfg.clone()),
            tls12: false,
        };
        let request = || {
            broker
                .client
                .post(format!("https://{addr}/oauth/refresh"))
                .body("fixture")
                .build()
                .unwrap()
        };
        drop(listener);
        let pinned = broker.send_with_route(request(), || Ok(None)).unwrap_err();
        assert!(proxy_refused(&pinned));
        let changed = broker
            .send_with_route(request(), || {
                Ok(Some(ProxyConfig {
                    https: Some("http://proxy.example.invalid:8080".into()),
                    ..cfg.clone()
                }))
            })
            .unwrap_err();
        assert!(proxy_refused(&changed));
        let direct = broker
            .send_with_route(request(), || Ok(Some(cfg.clone())))
            .unwrap_err();
        assert!(refused(&direct) && !proxy_refused(&direct), "{direct:?}");
        assert_eq!(broker.route, Some(cfg));
    }

    #[test]
    fn invalid_proxy_diagnostic_does_not_echo_credentials() {
        let cfg = ProxyConfig {
            https: Some("http://user:secret@[bad".into()),
            ..Default::default()
        };
        let error = build(Some(&cfg), false).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("/proxy"));
        assert!(!message.contains("secret"));
    }
}
