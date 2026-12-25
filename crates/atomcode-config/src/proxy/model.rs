//! `[network.model_proxy]`: an optional route for model requests alone.
//!
//! `[network.proxy]` is published through the process environment, so everything
//! this program starts inherits it. A model service reachable only through a
//! gateway must not drag `git`, `npm` or a web fetch through that gateway, so
//! this policy stays out of the environment: only the model HTTP clients ask
//! for it, once per request.
use super::{
    bypass_for, follow_system_routes, refreshed_follow_system_config, ProxyConfig,
    ProxyEnvSnapshot, ProxyMode,
};
use serde::{Deserialize, Serialize};
use std::sync::RwLock;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelProxyMode {
    /// Whatever `[network.proxy]` says.
    Inherit,
    FollowSystem,
    DefaultProxy,
    NoProxy,
}

impl ModelProxyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::FollowSystem => "follow_system",
            Self::DefaultProxy => "default_proxy",
            Self::NoProxy => "no_proxy",
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelProxyConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ModelProxyMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_proxy: Option<String>,
}

/// Addresses can carry a password, so a debug print names only the mode.
impl std::fmt::Debug for ModelProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelProxyConfig")
            .field("mode", &self.mode())
            .finish_non_exhaustive()
    }
}

/// Why a fixed model proxy cannot be used. Never carries the address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelProxyError {
    MissingAddress,
    InvalidAddress,
}

impl std::fmt::Display for ModelProxyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::MissingAddress => {
                "the model proxy has no address; set network.model_proxy.all (/config)"
            }
            Self::InvalidAddress => {
                "a proxy address must look like http://host:port or https://host:port"
            }
        })
    }
}

impl std::error::Error for ModelProxyError {}

fn filled(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The address as the model clients can use it. A bare `host:port` means HTTP,
/// as it does to curl; a scheme these clients cannot speak is refused here
/// rather than on the first request.
pub fn check_address(raw: &str) -> Result<String, ModelProxyError> {
    let raw = raw.trim();
    let address = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    let url = url::Url::parse(&address).map_err(|_| ModelProxyError::InvalidAddress)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().map_or(true, str::is_empty)
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ModelProxyError::InvalidAddress);
    }
    Ok(address)
}

/// An address fit for a screen: any account in it is hidden.
pub fn masked_address(raw: &str) -> String {
    let (scheme, rest) = raw
        .split_once("://")
        .map_or(("", raw), |(scheme, rest)| (scheme, rest));
    let shown = match rest.rfind('@') {
        Some(at) => format!("***@{}", &rest[at + 1..]),
        None => rest.to_owned(),
    };
    if scheme.is_empty() {
        shown
    } else {
        format!("{scheme}://{shown}")
    }
}

impl ModelProxyConfig {
    /// An address written without a mode means "use it": reading it as
    /// `inherit` would drop what the person wrote without a word.
    pub fn mode(&self) -> ModelProxyMode {
        self.mode.unwrap_or(if self.has_address() {
            ModelProxyMode::DefaultProxy
        } else {
            ModelProxyMode::Inherit
        })
    }

    /// Nothing written at all.
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }

    pub fn has_address(&self) -> bool {
        [&self.http, &self.https, &self.all]
            .into_iter()
            .any(|value| filled(value).is_some())
    }

    /// The one address `/config` shows, with any account hidden.
    pub fn shown_address(&self) -> String {
        filled(&self.all)
            .or_else(|| filled(&self.https))
            .or_else(|| filled(&self.http))
            .map(|address| masked_address(&address))
            .unwrap_or_default()
    }

    /// The fixed route, when that is what this policy asks for. A scheme with
    /// no address of its own uses `all`; one with neither goes direct.
    pub fn fixed(&self) -> Result<Option<ProxyConfig>, ModelProxyError> {
        if self.mode() != ModelProxyMode::DefaultProxy {
            return Ok(None);
        }
        if !self.has_address() {
            return Err(ModelProxyError::MissingAddress);
        }
        let route = |own: &Option<String>| {
            filled(own)
                .or_else(|| filled(&self.all))
                .map(|address| check_address(&address))
                .transpose()
        };
        let mut routes = ProxyEnvSnapshot {
            http: route(&self.http)?,
            https: route(&self.https)?,
            all: None,
            no_proxy: filled(&self.no_proxy),
        };
        routes.no_proxy = bypass_for(&routes);
        Ok(Some(ProxyConfig {
            mode: ProxyMode::DefaultProxy,
            http: routes.http,
            https: routes.https,
            all: None,
            no_proxy: routes.no_proxy,
        }))
    }

    /// The policy for one model request; `None` leaves `[network.proxy]` in
    /// charge. A broken fixed proxy is an error, never a direct connection.
    fn resolve(
        &self,
        inherit: impl FnOnce() -> anyhow::Result<Option<ProxyConfig>>,
        system: impl FnOnce() -> anyhow::Result<ProxyConfig>,
    ) -> anyhow::Result<Option<ProxyConfig>> {
        match self.mode() {
            ModelProxyMode::Inherit => inherit(),
            ModelProxyMode::FollowSystem => system().map(Some),
            ModelProxyMode::DefaultProxy => Ok(self.fixed()?),
            ModelProxyMode::NoProxy => Ok(Some(ProxyConfig {
                mode: ProxyMode::NoProxy,
                ..ProxyConfig::default()
            })),
        }
    }
}

static MODEL_PROXY: RwLock<Option<ModelProxyConfig>> = RwLock::new(None);

/// Install the policy. Live model clients pick it up on their next request.
pub fn set_model_proxy(cfg: &ModelProxyConfig) {
    *MODEL_PROXY.write().unwrap_or_else(|p| p.into_inner()) = Some(cfg.clone());
}

/// The installed policy; the default (inherit) when nothing installed one.
pub fn model_proxy() -> ModelProxyConfig {
    MODEL_PROXY
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .unwrap_or_default()
}

/// The route for the next model request. Blocking for the same reasons as
/// [`refreshed_follow_system_config`].
pub fn refreshed_model_config() -> anyhow::Result<Option<ProxyConfig>> {
    model_proxy().resolve(refreshed_follow_system_config, || {
        Ok(follow_system_routes(
            &crate::system_proxy::resolve_checked()?
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> ModelProxyConfig {
        toml::from_str(text).unwrap()
    }

    fn resolve(cfg: &ModelProxyConfig) -> anyhow::Result<Option<ProxyConfig>> {
        cfg.resolve(
            || Ok(None),
            || {
                Ok(ProxyConfig {
                    https: Some("http://system:1".into()),
                    ..Default::default()
                })
            },
        )
    }

    #[test]
    fn unset_inherits_and_each_mode_is_its_own_route() {
        assert_eq!(resolve(&ModelProxyConfig::default()).unwrap(), None);
        assert_eq!(
            resolve(&parse("mode = 'inherit'\nall = 'http://a:1'")).unwrap(),
            None
        );
        let off = resolve(&parse("mode = 'no_proxy'\nall = 'http://a:1'"))
            .unwrap()
            .unwrap();
        assert_eq!(
            (off.mode, off.http, off.https),
            (ProxyMode::NoProxy, None, None)
        );
        let system = resolve(&parse("mode = 'follow_system'")).unwrap().unwrap();
        assert_eq!(system.https.as_deref(), Some("http://system:1"));
    }

    #[test]
    fn an_address_alone_is_used_for_both_schemes_and_never_for_loopback() {
        let route = resolve(&parse("all = 'gateway:7890'\nno_proxy = 'corp.example'"))
            .unwrap()
            .unwrap();
        assert_eq!(route.http.as_deref(), Some("http://gateway:7890"));
        assert_eq!(route.https, route.http);
        assert_eq!(
            route.no_proxy.as_deref(),
            Some("corp.example,localhost,127.0.0.1,::1")
        );
        let split = resolve(&parse("https = 'http://a:1'\nall = 'http://b:2'"))
            .unwrap()
            .unwrap();
        assert_eq!(split.https.as_deref(), Some("http://a:1"));
        assert_eq!(split.http.as_deref(), Some("http://b:2"));
    }

    #[test]
    fn a_fixed_proxy_that_cannot_work_is_an_error_not_a_direct_route() {
        for (text, wanted) in [
            ("mode = 'default_proxy'", ModelProxyError::MissingAddress),
            (
                "mode = 'default_proxy'\nall = '  '",
                ModelProxyError::MissingAddress,
            ),
            (
                "all = 'socks5://user:secret@a:1'",
                ModelProxyError::InvalidAddress,
            ),
            ("all = 'http://'", ModelProxyError::InvalidAddress),
            ("all = 'http://a:1/path'", ModelProxyError::InvalidAddress),
        ] {
            let error = resolve(&parse(text)).unwrap_err();
            assert_eq!(error.downcast_ref(), Some(&wanted), "{text}");
            assert!(!format!("{error:#} {:?}", parse(text)).contains("secret"));
        }
    }

    #[test]
    fn a_shown_address_hides_the_account() {
        assert_eq!(masked_address("http://u:p@ss@h:1"), "http://***@h:1");
        assert_eq!(masked_address("u:p@h:1"), "***@h:1");
        assert_eq!(masked_address("http://h:1"), "http://h:1");
    }
}
