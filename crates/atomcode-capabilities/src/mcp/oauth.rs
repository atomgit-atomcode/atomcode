//! OAuth token storage and login helpers for remote MCP.

use atomcode_i18n::product::{t, Msg};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use super::config::{
    McpConfigSource, McpHttpAuthConfig, McpOAuthConfig, McpServerConfig, McpTransportConfig,
};

const GITHUB_AUTHORIZE_URL: &str = "https://github.com/login/oauth/authorize";
const GITHUB_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const GITHUB_MCP_RESOURCE: &str = "https://api.githubcopilot.com/mcp/";

/// How long one OAuth request may spend *connecting*.
///
/// Spelled out because reqwest's default is `None` (its `connect_timeout` and
/// `timeout` both start unset), which leaves a host that swallows packets to
/// the kernel: ~75s of SYN retries on macOS, and that is one candidate URL.
const OAUTH_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one OAuth request may take end to end — discovery, dynamic client
/// registration, the token exchange. The wait for the browser is a different
/// thing and is bounded by [`McpOAuthLoginStop::timeout`].
const OAUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The client every request in this module goes through: the process proxy
/// policy, then the timeouts above.
fn oauth_client() -> Result<reqwest::blocking::Client> {
    crate::proxy::apply_blocking_proxy_policy(reqwest::blocking::Client::builder())
        .connect_timeout(OAUTH_CONNECT_TIMEOUT)
        .timeout(OAUTH_REQUEST_TIMEOUT)
        .build()
        // No `Client::new()` fallback — it panics on TLS/resolver init
        // failure and `panic = "abort"` turns that into a process kill.
        .context(t(Msg::CapFailedBuildMcpOauthHttpClient))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpOAuthToken {
    #[serde(default)]
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default = "default_token_type")]
    pub token_type: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct McpOAuthLoginOptions {
    pub client_id: Option<String>,
    pub client_secret_env: Option<String>,
    pub scopes: Vec<String>,
}

impl McpOAuthLoginOptions {
    /// The options a login started with nothing but the server's name should use.
    ///
    /// A GitHub-provider server has no dynamic client registration to fall back
    /// on, so its client id comes from `ATOMCODE_GITHUB_MCP_CLIENT_ID` — the same
    /// rule `atomcode mcp login` applies when no `--client-id` is given. Everything
    /// else is left to the server's own `auth` block.
    pub fn for_server(server: &McpServerConfig) -> Self {
        let is_github = matches!(
            &server.config,
            McpTransportConfig::Http {
                auth: Some(McpHttpAuthConfig::OAuth(auth)),
                ..
            } if auth.provider.as_deref() == Some("github")
        );
        Self {
            client_id: if is_github {
                std::env::var("ATOMCODE_GITHUB_MCP_CLIENT_ID").ok()
            } else {
                None
            },
            client_secret_env: None,
            scopes: Vec::new(),
        }
    }
}

/// How a login that is not the only thing running gives up.
///
/// The browser half of a login is open-ended: a person can close the tab and
/// never come back, and the callback listener would wait on them forever. A
/// terminal command can afford that (Ctrl-C ends the process); a runtime that
/// has other work to answer cannot, so it hands over a flag to raise when it
/// shuts down and a bound on how long the browser gets.
#[derive(Debug, Clone)]
pub struct McpOAuthLoginStop {
    pub cancel: Arc<AtomicBool>,
    pub timeout: Duration,
}

/// How often a stoppable wait looks at its flag. Short enough that a shutdown
/// is not held up noticeably, long enough not to spin.
const CALLBACK_POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Default, Serialize, Deserialize)]
struct McpAuthFile {
    #[serde(default)]
    servers: BTreeMap<String, McpOAuthToken>,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    scope: String,
}

#[derive(Debug, Deserialize)]
struct ClientRegistrationResponse {
    client_id: String,
    #[serde(default)]
    #[serde(rename = "client_secret")]
    _client_secret: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ProtectedResourceMetadata {
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct AuthorizationServerMetadata {
    #[serde(default)]
    issuer: Option<String>,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    #[serde(rename = "scopes_supported")]
    _scopes_supported: Vec<String>,
}

/// Where MCP servers' OAuth tokens are kept: `mcp_auth.toml` in the user tree, or
/// a document the host keeps ([`McpTokenStore::hosted`]) — the same TOML either way.
#[derive(Clone, Debug)]
pub struct McpTokenStore {
    backing: TokenBacking,
}

#[derive(Clone, Debug)]
enum TokenBacking {
    File(PathBuf),
    Hosted(Arc<dyn atomcode_config::DocumentStore>),
}

/// How a host-kept token document is named in an error.
const HOSTED_TOKENS: &str = "the MCP OAuth tokens the host keeps";

impl McpTokenStore {
    /// The store in a user tree: `<user tree>/mcp_auth.toml`.
    pub fn in_tree(user_dir: &Path) -> Self {
        Self::new(user_dir.join("mcp_auth.toml"))
    }

    pub fn new(path: PathBuf) -> Self {
        Self {
            backing: TokenBacking::File(path),
        }
    }

    /// Tokens the host keeps — encrypted, say — in the format `mcp_auth.toml` has.
    /// Every save and delete is one [`update`](atomcode_config::DocumentStore::update),
    /// so two refreshes at once each keep the other's token.
    pub fn hosted(store: Arc<dyn atomcode_config::DocumentStore>) -> Self {
        Self {
            backing: TokenBacking::Hosted(store),
        }
    }

    pub fn load_token(&self, server_name: &str) -> Result<Option<McpOAuthToken>> {
        match &self.backing {
            TokenBacking::File(path) => Ok(load_auth_file(path)?.servers.remove(server_name)),
            TokenBacking::Hosted(store) => {
                let text = store.read().with_context(|| {
                    t(Msg::CapFailedRead2 {
                        hosted_tokens: &HOSTED_TOKENS.to_string(),
                    })
                    .into_owned()
                })?;
                Ok(parse_hosted_tokens(text.as_deref())?
                    .servers
                    .remove(server_name))
            }
        }
    }

    pub fn save_token(&self, server_name: &str, token: McpOAuthToken) -> Result<()> {
        match &self.backing {
            TokenBacking::File(path) => update_auth_file(path, |file| {
                file.servers.insert(server_name.to_string(), token);
            }),
            TokenBacking::Hosted(store) => {
                let mut token = Some(token);
                store.update(&mut |text| {
                    let mut file = parse_hosted_tokens(text)?;
                    if let Some(token) = token.take() {
                        file.servers.insert(server_name.to_string(), token);
                    }
                    Ok(Some(serialize_tokens(&file)?))
                })
            }
        }
    }

    pub fn delete_token(&self, server_name: &str) -> Result<bool> {
        match &self.backing {
            TokenBacking::File(path) => {
                update_auth_file(path, |file| file.servers.remove(server_name).is_some())
            }
            TokenBacking::Hosted(store) => {
                let mut removed = false;
                store.update(&mut |text| {
                    let mut file = parse_hosted_tokens(text)?;
                    removed = file.servers.remove(server_name).is_some();
                    Ok(Some(serialize_tokens(&file)?))
                })?;
                Ok(removed)
            }
        }
    }
}

fn load_auth_file(path: &Path) -> Result<McpAuthFile> {
    if !path.exists() {
        return Ok(McpAuthFile::default());
    }
    let text = std::fs::read_to_string(path).with_context(|| {
        t(Msg::CapFailedRead3 {
            path: &path.display().to_string(),
        })
        .into_owned()
    })?;
    toml::from_str(&text).with_context(|| {
        t(Msg::CapInvalid {
            path: &path.display().to_string(),
        })
        .into_owned()
    })
}

/// Read, change and write under one lock: two servers refreshing at once would
/// otherwise each write the file without the other's new token.
fn update_auth_file<T>(path: &Path, change: impl FnOnce(&mut McpAuthFile) -> T) -> Result<T> {
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| {
            t(Msg::CapFailedOpenLock {
                path: &path.display().to_string(),
            })
            .into_owned()
        })?;
    match lock.lock() {
        // Some network file systems have no locks; the write is still atomic.
        Err(error) if error.kind() != std::io::ErrorKind::Unsupported => {
            return Err(error).with_context(|| {
                t(Msg::CapFailedLock {
                    path: &path.display().to_string(),
                })
                .into_owned()
            });
        }
        _ => {}
    }
    let mut file = load_auth_file(path)?;
    let changed = change(&mut file);
    save_auth_file(path, &file)?;
    Ok(changed)
}

fn save_auth_file(path: &Path, file: &McpAuthFile) -> Result<()> {
    let text = serialize_tokens(file)?;
    crate::fs::atomic_write(path, text.as_bytes(), 0o600).with_context(|| {
        t(Msg::CapFailedWrite {
            path: &path.display().to_string(),
        })
        .into_owned()
    })
}

fn parse_hosted_tokens(text: Option<&str>) -> Result<McpAuthFile> {
    match text {
        None => Ok(McpAuthFile::default()),
        Some(text) => toml::from_str(text).with_context(|| format!("Invalid {HOSTED_TOKENS}")),
    }
}

fn serialize_tokens(file: &McpAuthFile) -> Result<String> {
    toml::to_string_pretty(file).context(t(Msg::CapFailedSerializeMcpAuth))
}

pub fn token_is_expired(token: &McpOAuthToken) -> bool {
    let Some(expires_at) = token.expires_at else {
        return false;
    };
    now_unix() + 60 >= expires_at
}

/// Refresh an expired MCP OAuth token when refresh metadata is available.
/// The refreshed token is saved back into `store`.
pub fn refresh_mcp_oauth_token(
    server_name: &str,
    token: &McpOAuthToken,
    store: &McpTokenStore,
) -> Result<McpOAuthToken> {
    let Some(refresh_token) = token.refresh_token.as_deref() else {
        bail!(t(Msg::CapMcpServerOauthTokenExpiredRefresh {
            server_name: &server_name.to_string()
        }));
    };
    let Some(token_endpoint) = token.token_endpoint.as_deref() else {
        bail!(t(Msg::CapMcpServerOauthTokenExpiredSaved {
            server_name: &server_name.to_string()
        }));
    };
    let Some(client_id) = token.client_id.as_deref() else {
        bail!(t(Msg::CapMcpServerOauthTokenExpiredSaved2 {
            server_name: &server_name.to_string()
        }));
    };

    let client_secret = token
        .client_secret_env
        .as_deref()
        .and_then(|name| std::env::var(name).ok());
    let mut form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.to_string()),
        ("client_id", client_id.to_string()),
    ];
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }
    if let Some(resource) = &token.resource {
        form.push(("resource", resource.clone()));
    }

    let client = oauth_client()?;
    let resp = client
        .post(token_endpoint)
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .context(t(Msg::CapFailedRefreshMcpOauthToken))?;
    if !resp.status().is_success() {
        bail!(t(Msg::CapMcpOauthRefreshFailedHttp {
            status: &resp.status().to_string()
        }));
    }
    let refreshed: TokenResponse = resp
        .json()
        .context(t(Msg::CapFailedParseMcpOauthRefreshResponse))?;
    let mut new_token = token_from_response(
        refreshed,
        token.provider.clone(),
        token.issuer.clone(),
        token.resource.clone(),
        Some(client_id.to_string()),
        token.client_secret_env.clone(),
        Some(token_endpoint.to_string()),
    );
    if new_token.refresh_token.is_none() {
        new_token.refresh_token = token.refresh_token.clone();
    }
    store.save_token(server_name, new_token.clone())?;
    Ok(new_token)
}

/// What a sign-in is doing, told to the caller as it happens.
///
/// The authorization URL is one of these because it is the thing a person may
/// have to copy by hand (a remote shell has no browser to open). The other is
/// here because these steps have a network and a browser in them, and each can
/// last as long as a connect timeout or a second factor: a panel that reads
/// 「认证」 for the whole of one cannot be told apart from a panel that has hung,
/// which is what a sign-in on a dead network used to look like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpOAuthStep<'a> {
    /// About to talk to `host` — asking it where its OAuth lives (RFC 9728 /
    /// RFC 8414), or trading the code for a token on it.
    Asking { host: &'a str },
    /// The browser is open on `url` and the loopback listener is waiting for
    /// the redirect. Said just *before* it is opened, so it can still be copied
    /// by someone whose browser never came up.
    WaitingForBrowser { url: &'a str },
}

/// Sign in to an OAuth MCP server: open the browser, wait for it to come back,
/// save the token.
///
/// `announce` is handed each [`McpOAuthStep`] as it starts. What it does with
/// them is the caller's business: a terminal command prints them, a runtime
/// behind a full-screen UI must not, because this process's stdout is that UI.
/// Nothing in this module writes to stdout or stderr itself.
///
/// The token is saved in `user_dir`'s `mcp_auth.toml`.
pub fn login_mcp_oauth(
    server: &McpServerConfig,
    opts: McpOAuthLoginOptions,
    user_dir: &Path,
    announce: &dyn Fn(McpOAuthStep<'_>),
) -> Result<McpOAuthToken> {
    let tokens = McpTokenStore::in_tree(user_dir);
    login_mcp_oauth_with(server, opts, user_dir, &tokens, None, announce)
}

/// [`login_mcp_oauth_until`], saving the token in `tokens` — for a host that keeps
/// them itself ([`McpTokenStore::hosted`]) — rather than in `user_dir`'s
/// `mcp_auth.toml`. `stop` is optional, as the two functions above differ by it.
pub fn login_mcp_oauth_saving_to(
    server: &McpServerConfig,
    opts: McpOAuthLoginOptions,
    user_dir: &Path,
    tokens: &McpTokenStore,
    stop: Option<&McpOAuthLoginStop>,
    announce: &dyn Fn(McpOAuthStep<'_>),
) -> Result<McpOAuthToken> {
    login_mcp_oauth_with(server, opts, user_dir, tokens, stop, announce)
}

/// [`login_mcp_oauth`], but giving up when `stop` says so: when its flag is
/// raised, or when the browser has not come back within its timeout.
///
/// Only the wait for the browser is stoppable. The requests around it are
/// bounded by [`OAUTH_CONNECT_TIMEOUT`] / [`OAUTH_REQUEST_TIMEOUT`], and a host
/// that cannot be reached ends the walk right there ([`walk_candidates`]).
pub fn login_mcp_oauth_until(
    server: &McpServerConfig,
    opts: McpOAuthLoginOptions,
    user_dir: &Path,
    stop: &McpOAuthLoginStop,
    announce: &dyn Fn(McpOAuthStep<'_>),
) -> Result<McpOAuthToken> {
    let tokens = McpTokenStore::in_tree(user_dir);
    login_mcp_oauth_with(server, opts, user_dir, &tokens, Some(stop), announce)
}

fn login_mcp_oauth_with(
    server: &McpServerConfig,
    opts: McpOAuthLoginOptions,
    user_dir: &Path,
    tokens: &McpTokenStore,
    stop: Option<&McpOAuthLoginStop>,
    announce: &dyn Fn(McpOAuthStep<'_>),
) -> Result<McpOAuthToken> {
    let (url, auth) = match &server.config {
        McpTransportConfig::Http {
            url,
            auth: Some(McpHttpAuthConfig::OAuth(auth)),
            ..
        } => (url.as_str(), auth.clone()),
        McpTransportConfig::Http { .. } => {
            bail!(t(Msg::CapMcpServerHttpUseOauthAuth {
                name: &server.name.to_string()
            }))
        }
        McpTransportConfig::Stdio { .. } => {
            bail!(t(Msg::CapMcpServerUsesStdioOauthLogin {
                name: &server.name.to_string()
            }))
        }
    };

    if auth.provider.as_deref() == Some("github")
        && auth.issuer.is_none()
        && auth.resource.is_none()
        && opts.client_id.is_some()
    {
        let client_secret_env = opts.client_secret_env.or(auth.client_secret_env.clone());
        return login_github_oauth_with(
            &server.name,
            opts.client_id.as_deref().unwrap_or_default(),
            client_secret_env.as_deref(),
            if opts.scopes.is_empty() {
                &auth.scopes
            } else {
                &opts.scopes
            },
            tokens,
            stop,
            announce,
        );
    }

    let client = oauth_client()?;
    announce(McpOAuthStep::Asking {
        host: &host_of(url),
    });
    let discovered = discover_oauth_metadata(&client, url, &auth)?;
    let (redirect_uri, listener) = bind_callback_listener()?;
    let state = Uuid::new_v4().to_string();
    let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let challenge = base64_url_no_pad(&Sha256::digest(verifier.as_bytes()));

    let client_secret_env = opts.client_secret_env.or(auth.client_secret_env.clone());
    let client_secret = client_secret_env
        .as_deref()
        .and_then(|name| std::env::var(name).ok());
    let client_id = match opts.client_id.or(auth.client_id.clone()) {
        Some(id) => id,
        None => {
            register_oauth_client(
                &client,
                &discovered.metadata,
                &redirect_uri,
                server,
                user_dir,
            )?
            .client_id
        }
    };
    let scopes = if !opts.scopes.is_empty() {
        opts.scopes
    } else if !auth.scopes.is_empty() {
        auth.scopes.clone()
    } else {
        Vec::new()
    };

    let mut authorize_url = Url::parse(&discovered.metadata.authorization_endpoint)
        .context(t(Msg::CapInvalidOauthAuthorizationEndpoint))?;
    authorize_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");
    if !scopes.is_empty() {
        authorize_url
            .query_pairs_mut()
            .append_pair("scope", &scopes.join(" "));
    }
    if let Some(resource) = &discovered.resource {
        authorize_url
            .query_pairs_mut()
            .append_pair("resource", resource);
    }

    announce(McpOAuthStep::WaitingForBrowser {
        url: authorize_url.as_str(),
    });
    // The URL is already on screen, so a failed launch is not fatal — but it is
    // worth a line: on Android the launch is refused by design, and "nothing
    // happened" is a worse answer than why.
    if let Err(error) = open_browser(authorize_url.as_str()) {
        tracing::info!(%error, "could not open a browser for the OAuth URL");
    }
    let (code, returned_state) = await_oauth_callback(listener, stop)?;
    if returned_state != state {
        bail!(t(Msg::CapOauthStateMismatch));
    }

    let mut form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code),
        ("client_id", client_id.clone()),
        ("redirect_uri", redirect_uri),
        ("code_verifier", verifier),
    ];
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }
    if let Some(resource) = &discovered.resource {
        form.push(("resource", resource.clone()));
    }

    announce(McpOAuthStep::Asking {
        host: &host_of(&discovered.metadata.token_endpoint),
    });
    let resp = client
        .post(&discovered.metadata.token_endpoint)
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .context(t(Msg::CapFailedExchangeMcpOauthCode))?;
    if !resp.status().is_success() {
        bail!(t(Msg::CapMcpOauthTokenExchangeFailedHttp {
            status: &resp.status().to_string()
        }));
    }
    let token: TokenResponse = resp
        .json()
        .context(t(Msg::CapFailedParseMcpOauthTokenResponse))?;
    let token = token_from_response(
        token,
        auth.provider.unwrap_or_else(|| server.name.clone()),
        discovered.metadata.issuer,
        discovered.resource,
        Some(client_id),
        client_secret_env,
        Some(discovered.metadata.token_endpoint),
    );
    tokens.save_token(&server.name, token.clone())?;
    Ok(token)
}

/// The bring-your-own GitHub OAuth App flow. `announce` gets the steps, as in
/// [`login_mcp_oauth`].
pub fn login_github_oauth(
    server_name: &str,
    client_id: &str,
    client_secret_env: Option<&str>,
    scopes: &[String],
    user_dir: &Path,
    announce: &dyn Fn(McpOAuthStep<'_>),
) -> Result<McpOAuthToken> {
    login_github_oauth_with(
        server_name,
        client_id,
        client_secret_env,
        scopes,
        &McpTokenStore::in_tree(user_dir),
        None,
        announce,
    )
}

fn login_github_oauth_with(
    server_name: &str,
    client_id: &str,
    client_secret_env: Option<&str>,
    scopes: &[String],
    tokens: &McpTokenStore,
    stop: Option<&McpOAuthLoginStop>,
    announce: &dyn Fn(McpOAuthStep<'_>),
) -> Result<McpOAuthToken> {
    if client_id.trim().is_empty() {
        bail!(t(Msg::CapGithubOauthClientIdRequired));
    }
    let Some(client_secret_env) = client_secret_env else {
        bail!(t(Msg::CapGithubMcpOauthBringYourOwn {
            server_name: &server_name.to_string()
        }));
    };
    let client_secret = std::env::var(client_secret_env).with_context(|| {
        t(Msg::CapGithubMcpOauthClientSecretEnvironment {
            client_secret_env: &client_secret_env.to_string(),
        })
        .into_owned()
    })?;

    let (redirect_uri, listener) = bind_callback_listener()?;
    let state = Uuid::new_v4().to_string();
    let scope = if scopes.is_empty() {
        "repo read:org notifications".to_string()
    } else {
        scopes.join(" ")
    };

    let mut url = Url::parse(GITHUB_AUTHORIZE_URL)?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", &scope)
        .append_pair("state", &state);

    announce(McpOAuthStep::WaitingForBrowser { url: url.as_str() });
    if let Err(error) = open_browser(url.as_str()) {
        tracing::info!(%error, "could not open a browser for the OAuth URL");
    }

    let (code, returned_state) = await_oauth_callback(listener, stop)?;
    if returned_state != state {
        bail!(t(Msg::CapOauthStateMismatch));
    }

    announce(McpOAuthStep::Asking {
        host: &host_of(GITHUB_TOKEN_URL),
    });
    let client = oauth_client()?;
    let resp = client
        .post(GITHUB_TOKEN_URL)
        .header("Accept", "application/json")
        .form(&[
            ("client_id", client_id),
            ("client_secret", &client_secret),
            ("code", &code),
            ("redirect_uri", &redirect_uri),
        ])
        .send()
        .context(t(Msg::CapFailedExchangeGithubOauthCode))?;
    if !resp.status().is_success() {
        bail!(t(Msg::CapGithubOauthTokenExchangeFailedHttp {
            status: &resp.status().to_string()
        }));
    }
    let token: TokenResponse = resp
        .json()
        .context(t(Msg::CapFailedParseGithubOauthTokenResponse))?;
    let token = token_from_response(
        token,
        "github".to_string(),
        Some("https://github.com".to_string()),
        Some(GITHUB_MCP_RESOURCE.to_string()),
        Some(client_id.to_string()),
        Some(client_secret_env.to_string()),
        Some(GITHUB_TOKEN_URL.to_string()),
    );
    tokens.save_token(server_name, token.clone())?;
    Ok(token)
}

struct DiscoveredOAuth {
    metadata: AuthorizationServerMetadata,
    resource: Option<String>,
}

/// What one candidate URL came to.
enum Unreached {
    /// The host answered — just not with the document we asked for: a 404, a
    /// status we will not follow, a body that does not parse. The next path
    /// shape is worth a try.
    Missing(anyhow::Error),
    /// The host never answered: the connection failed, or the request ran out
    /// of time. Every remaining candidate is that same host on that same
    /// network, so walking them changes nothing and costs the person the wait.
    Unreachable(anyhow::Error),
}

impl Unreached {
    /// Sort a failed request by whether the host was reached at all.
    ///
    /// Only a failure to *reach* it ends the walk early; an HTTP status or an
    /// unparsable body means we did reach it, and one path shape out of several
    /// serving the `.well-known` document is exactly what the list is for.
    fn of(error: reqwest::Error, what: &str, url: &str) -> Self {
        let reached = !is_unreachable(&error);
        let error = anyhow::Error::new(error).context(
            t(Msg::CapMcpOauthRequestFailed {
                what: &what.to_string(),
                url: &url.to_string(),
            })
            .into_owned(),
        );
        if reached {
            Self::Missing(error)
        } else {
            Self::Unreachable(error.context(unreachable_advice(url)))
        }
    }

    /// The verdict as a plain error, for a caller that has no list to walk.
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Missing(error) | Self::Unreachable(error) => error,
        }
    }
}

/// Whether a request failed to reach the host at all, as opposed to reaching it
/// and being told no.
fn is_unreachable(error: &reqwest::Error) -> bool {
    error.is_connect() || error.is_timeout()
}

/// The host of `url`, for naming which one a step is talking to. Falls back to
/// the whole string: a URL that will not parse is still worth showing.
fn host_of(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_string))
        .unwrap_or_else(|| url.to_string())
}

/// Said when a host could not be reached. Named for what a person can act on:
/// their connection, or the proxy this process is told to use.
fn unreachable_advice(url: &str) -> String {
    let host = host_of(url);
    t(Msg::CapReachNetworkLooksUnreachableHereHost {
        host: &host.to_string(),
    })
    .into_owned()
}

/// Try candidate URLs in order until one produces the document.
///
/// The reason [`Unreached::Unreachable`] returns instead of being recorded: the
/// discovery has up to ten candidates, and with no explicit timeout each of
/// them can hang for as long as the kernel takes to give up. A person whose
/// network is simply down should be told that after the first one, not after
/// all of them.
fn walk_candidates<T>(
    what: &str,
    candidates: &[String],
    mut fetch: impl FnMut(&str) -> std::result::Result<T, Unreached>,
) -> Result<T> {
    let mut last_missing: Option<anyhow::Error> = None;
    for url in candidates {
        match fetch(url) {
            Ok(document) => return Ok(document),
            Err(Unreached::Missing(error)) => last_missing = Some(error),
            Err(Unreached::Unreachable(error)) => return Err(error),
        }
    }
    Err(last_missing.unwrap_or_else(|| {
        anyhow::anyhow!(t(Msg::CapMcpOauthNoUrlCandidateTry {
            what: &what.to_string()
        }))
    }))
}

fn discover_oauth_metadata(
    client: &reqwest::blocking::Client,
    mcp_url: &str,
    auth: &McpOAuthConfig,
) -> Result<DiscoveredOAuth> {
    if let Some(issuer) = &auth.issuer {
        let metadata = fetch_authorization_server_metadata(client, issuer)?;
        return Ok(DiscoveredOAuth {
            metadata,
            resource: auth.resource.clone().or_else(|| Some(mcp_url.to_string())),
        });
    }

    let resource_metadata_urls = discover_resource_metadata_urls(client, mcp_url, auth)?;
    let prm: ProtectedResourceMetadata =
        walk_candidates("resource metadata", &resource_metadata_urls, |url| {
            client
                .get(url)
                .header("Accept", "application/json")
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.json::<ProtectedResourceMetadata>())
                .map_err(|error| Unreached::of(error, "resource metadata", url))
        })?;
    let auth_server = prm
        .authorization_servers
        .first()
        .ok_or_else(|| anyhow::anyhow!(t(Msg::CapMcpOauthResourceMetadataAuthorizationServers)))?;
    let metadata = fetch_authorization_server_metadata(client, auth_server)?;
    Ok(DiscoveredOAuth {
        metadata,
        resource: auth
            .resource
            .clone()
            .or(prm.resource)
            .or_else(|| Some(mcp_url.to_string())),
    })
}

/// Candidate RFC 9728 protected-resource-metadata URLs to try, best first.
/// A `WWW-Authenticate: … resource_metadata="…"` challenge (or an explicit
/// `auth.resource` pointing at a `.well-known` doc) pins the exact URL; otherwise
/// we fall back to all path shapes of the well-known document (insert / append /
/// origin-root — see [`well_known_metadata_urls`]).
fn discover_resource_metadata_urls(
    client: &reqwest::blocking::Client,
    mcp_url: &str,
    auth: &McpOAuthConfig,
) -> Result<Vec<String>> {
    if let Some(resource) = &auth.resource {
        if resource.contains("/.well-known/") {
            return Ok(vec![resource.clone()]);
        }
    }

    let probe = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": super::types::initialize_params()
    });
    match client
        .post(mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .json(&probe)
        .send()
    {
        Ok(resp) => {
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED
                || resp.status() == reqwest::StatusCode::FORBIDDEN
            {
                if let Some(header) = resp
                    .headers()
                    .get(reqwest::header::WWW_AUTHENTICATE)
                    .and_then(|v| v.to_str().ok())
                {
                    if let Some(url) = parse_www_authenticate_resource_metadata(header) {
                        return Ok(vec![url]);
                    }
                }
            }
        }
        // This probe is the first request a sign-in makes, and the candidates
        // below live on this same host — so "cannot reach it" is the answer,
        // rather than the first of a dozen waits that each end the same way.
        Err(error) if is_unreachable(&error) => {
            return Err(Unreached::of(error, "server probe", mcp_url).into_error())
        }
        // Reached it and got something else: the status tells us nothing about
        // where the metadata is, so fall back to the well-known shapes.
        Err(_) => {}
    }

    let candidates = well_known_metadata_urls(mcp_url, "oauth-protected-resource");
    if candidates.is_empty() {
        bail!(t(Msg::CapInvalidMcpServerUrl {
            mcp_url: &mcp_url.to_string()
        }));
    }
    Ok(candidates)
}

pub fn parse_www_authenticate_resource_metadata(header: &str) -> Option<String> {
    for part in header.split(',') {
        let part = part.trim().strip_prefix("Bearer ").unwrap_or(part.trim());
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("resource_metadata") {
            return Some(value.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// Candidate `.well-known` metadata URLs for `base_url` + a well-known `suffix`
/// (e.g. `oauth-authorization-server`), most-canonical first, deduped.
///
/// For a base WITH a path (`https://host/docs`), RFC 8414 §3.1 / RFC 9728 §3.1
/// put the document at the path-INSERT form `https://host/.well-known/<suffix>/docs`.
/// atomcode previously only built the naive APPEND (`https://host/docs/.well-known/<suffix>`),
/// which 404s on gateways that route by sub-path (e.g. `mcp.espressif.com/docs`,
/// which serves `…/.well-known/oauth-protected-resource/docs`). We now try, in
/// order: insert (spec-canonical) → append (OIDC/legacy) → origin-root. A base
/// with no path collapses all three to the single origin-root form, so existing
/// servers see identical behaviour. Mirrors oh-my-pi's `buildWellKnownUrls`.
fn well_known_metadata_urls(base_url: &str, suffix: &str) -> Vec<String> {
    let Ok(parsed) = Url::parse(base_url) else {
        return Vec::new();
    };
    let origin = parsed.origin().ascii_serialization();
    let path = parsed.path().trim_end_matches('/'); // "" when the base is origin-only
    let mut candidates = Vec::new();
    if !path.is_empty() {
        // RFC 8414 §3.1 path-ful (insert the well-known segment before the path):
        candidates.push(format!("{origin}/.well-known/{suffix}{path}"));
        // OIDC Discovery / legacy (append to the full issuer):
        candidates.push(format!("{origin}{path}/.well-known/{suffix}"));
    }
    // Origin-root default (also the RFC 8414 form when the issuer has no path).
    let root = format!("{origin}/.well-known/{suffix}");
    if !candidates.contains(&root) {
        candidates.push(root);
    }
    candidates
}

fn fetch_authorization_server_metadata(
    client: &reqwest::blocking::Client,
    issuer: &str,
) -> Result<AuthorizationServerMetadata> {
    if issuer.contains("/.well-known/") {
        return fetch_metadata_url(client, issuer).map_err(Unreached::into_error);
    }
    // Try the RFC 8414 form AND the OIDC form, each across all path shapes.
    let candidates: Vec<String> = ["oauth-authorization-server", "openid-configuration"]
        .iter()
        .flat_map(|suffix| well_known_metadata_urls(issuer, suffix))
        .collect();
    walk_candidates("authorization server metadata", &candidates, |url| {
        fetch_metadata_url(client, url)
    })
}

/// Read one `.well-known` metadata document, sorted for the walk.
fn fetch_metadata_url(
    client: &reqwest::blocking::Client,
    url: &str,
) -> std::result::Result<AuthorizationServerMetadata, Unreached> {
    client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.json())
        .map_err(|error| Unreached::of(error, "authorization server metadata", url))
}

/// What to do when a server needs a client registered by hand: where *this*
/// server is configured, and the lines to put there.
///
/// Said where it is needed, not as "your .mcp.json": a server in the user file
/// has no `.mcp.json` at all, and one a client injected has no file. The
/// secret is named by the variable that holds it, never written into the file.
fn client_id_advice(server: &McpServerConfig, user_dir: &Path) -> String {
    let name = &server.name;
    let entry = format!(
        "\"auth\": {{ \"type\": \"oauth\", \"client_id\": \"<client id>\", \
         \"client_secret_env\": \"<variable holding the client secret, if one was issued>\" }}"
    );
    let register = t(Msg::CapRegisterOauthAppProviderFirstCallback);
    match server.source {
        McpConfigSource::User => t(Msg::CapAddClientId {
            register: &register.to_string(),
            name: &name.to_string(),
            user_dir: &user_dir.join("mcp.json").display().to_string(),
            entry: &entry.to_string(),
        })
        .into_owned(),
        McpConfigSource::Project => t(Msg::CapAddClientIdMcpJsonProject {
            register: &register.to_string(),
            name: &name.to_string(),
            entry: &entry.to_string(),
        })
        .into_owned(),
        McpConfigSource::Driver => t(Msg::CapSuppliedClientStartedSessionReadFile {
            name: &name.to_string(),
        })
        .into_owned(),
    }
}

fn register_oauth_client(
    client: &reqwest::blocking::Client,
    metadata: &AuthorizationServerMetadata,
    redirect_uri: &str,
    server: &McpServerConfig,
    user_dir: &Path,
) -> Result<ClientRegistrationResponse> {
    let Some(registration_endpoint) = metadata.registration_endpoint.as_deref() else {
        bail!(t(Msg::CapMcpOauthNeedsPreRegisteredClient {
            name: &server.name.to_string(),
            user_dir: &client_id_advice(server, user_dir).to_string()
        }));
    };
    let resp = client
        .post(registration_endpoint)
        .header("Accept", "application/json")
        .json(&json!({
            "client_name": "AtomCode",
            "redirect_uris": [redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none"
        }))
        .send()
        .context(t(Msg::CapFailedDynamicallyRegisterMcpOauthClient))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().unwrap_or_default();
        if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::UNAUTHORIZED {
            bail!(t(Msg::CapMcpOauthDynamicClientRegistrationFailed {
                name: &server.name.to_string(),
                status: &status.to_string(),
                user_dir: &client_id_advice(server, user_dir).to_string(),
                body: &body.to_string()
            }));
        }
        bail!(t(Msg::CapMcpOauthDynamicClientRegistrationFailed2 {
            status: &status.to_string(),
            body: &body.to_string()
        }));
    }
    resp.json()
        .context(t(Msg::CapFailedParseMcpOauthDynamicClient))
}

fn token_from_response(
    token: TokenResponse,
    provider: String,
    issuer: Option<String>,
    resource: Option<String>,
    client_id: Option<String>,
    client_secret_env: Option<String>,
    token_endpoint: Option<String>,
) -> McpOAuthToken {
    McpOAuthToken {
        provider,
        issuer,
        token_type: token.token_type.unwrap_or_else(default_token_type),
        access_token: token.access_token,
        refresh_token: token.refresh_token,
        expires_at: token.expires_in.map(|seconds| now_unix() + seconds),
        scopes: token.scope.split_whitespace().map(str::to_string).collect(),
        resource,
        client_id,
        client_secret_env,
        token_endpoint,
    }
}

fn bind_callback_listener() -> Result<(String, TcpListener)> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .context(t(Msg::CapFailedBindLocalOauthCallbackListener))?;
    let port = listener.local_addr()?.port();
    Ok((format!("http://127.0.0.1:{}/callback", port), listener))
}

/// Wait for the browser to come back to the callback listener.
///
/// Without `stop` this is a plain blocking `accept`, which is what a terminal
/// command wants. With one, the listener is polled so the wait can end when the
/// flag is raised or the timeout runs out — and the connection that does arrive
/// gets a read timeout, because a client that connects and never sends would
/// otherwise hold the same wait open one step later.
fn accept_callback(listener: &TcpListener, stop: Option<&McpOAuthLoginStop>) -> Result<TcpStream> {
    let Some(stop) = stop else {
        let (stream, _) = listener
            .accept()
            .context(t(Msg::CapFailedAcceptOauthCallback))?;
        return Ok(stream);
    };
    listener
        .set_nonblocking(true)
        .context(t(Msg::CapFailedPollOauthCallbackListener))?;
    let deadline = Instant::now() + stop.timeout;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                // An accepted socket inherits non-blocking mode on some
                // platforms; the read below wants to block, with a bound.
                stream
                    .set_nonblocking(false)
                    .context(t(Msg::CapFailedReadOauthCallback))?;
                stream
                    .set_read_timeout(Some(stop.timeout.min(Duration::from_secs(30))))
                    .context(t(Msg::CapFailedReadOauthCallback))?;
                return Ok(stream);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if stop.cancel.load(Ordering::Acquire) {
                    bail!(t(Msg::CapMcpOauthLoginCancelledBeforeBrowser));
                }
                if Instant::now() >= deadline {
                    bail!(t(Msg::CapMcpOauthLoginTimedOutAfter {
                        seconds: &stop.timeout.as_secs().to_string()
                    }));
                }
                std::thread::sleep(CALLBACK_POLL);
            }
            Err(error) => return Err(error).context(t(Msg::CapFailedAcceptOauthCallback)),
        }
    }
}

fn await_oauth_callback(
    listener: TcpListener,
    stop: Option<&McpOAuthLoginStop>,
) -> Result<(String, String)> {
    let mut stream = accept_callback(&listener, stop)?;
    let mut buf = [0_u8; 4096];
    let n = stream
        .read(&mut buf)
        .context(t(Msg::CapFailedReadOauthCallback))?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| anyhow::anyhow!(t(Msg::CapInvalidOauthCallbackRequest)))?;
    let url = Url::parse(&format!("http://127.0.0.1{}", path))
        .context(t(Msg::CapInvalidOauthCallbackUrl))?;
    let code = url
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .ok_or_else(|| anyhow::anyhow!(t(Msg::CapOauthCallbackNotIncludeCode)))?;
    let state = url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .ok_or_else(|| anyhow::anyhow!(t(Msg::CapOauthCallbackNotIncludeState)))?;

    let body = t(Msg::CapAuthorizationCompleteYouCloseTab);
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(), body
    );
    let _ = stream.write_all(response.as_bytes());
    Ok((code, state))
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn default_token_type() -> String {
    "Bearer".to_string()
}

fn base64_url_no_pad(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | bytes[i + 2] as u32;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push(ALPHABET[(n & 0x3f) as usize] as char);
        i += 3;
    }
    match bytes.len() - i {
        1 => {
            let n = (bytes[i] as u32) << 16;
            out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        }
        2 => {
            let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
            out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
            out.push(ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        }
        _ => {}
    }
    out
}

#[cfg(target_os = "android")]
fn open_browser(_url: &str) -> Result<()> {
    // An app process cannot launch another app's activity: that needs an Intent
    // owned by the Kotlin shell. The caller has already announced the URL through
    // `McpOAuthStep::WaitingForBrowser`, so the person can open it from the UI —
    // saying so is better than a spawn error for a binary that never existed.
    anyhow::bail!(t(Msg::CapAndroidOpenAuthorizationUrlShownAbove))
}

#[cfg(target_os = "macos")]
fn open_browser(url: &str) -> Result<()> {
    std::process::Command::new("open")
        .arg(url)
        .spawn()
        .context(t(Msg::AuthFailedOpenBrowser))?;
    Ok(())
}

// HarmonyOS has `target_os = "linux"` and no `xdg-open`: reach the device browser
// via `aa` through the same helper `open_local_url` uses (MCP OAuth runs on a
// blocking worker, so `open_url`'s bounded wait is safe here).
#[cfg(all(target_os = "linux", target_env = "ohos"))]
fn open_browser(url: &str) -> Result<()> {
    atomcode_ohos_browser::open_url(url).map_err(anyhow::Error::msg)
}

// Termux ships `xdg-open` (termux-tools), handing the URL to Android. Not on
// Android itself: this product runs inside an app process, which cannot launch
// another app's activity — that path is the `target_os = "android"` arm above.
// HarmonyOS is excluded for the `open_browser` arm above (`not(target_env = "ohos")`),
// so no two arms are ever defined on one target (E0428).
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
fn open_browser(url: &str) -> Result<()> {
    std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context(t(Msg::AuthFailedOpenBrowser))?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn open_browser(url: &str) -> Result<()> {
    // Only web URLs reach the opener below: ShellExecuteW would otherwise treat
    // any other string as a file or a command to run, and the URL arrives from
    // the MCP server's OAuth metadata (remote-controlled).
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        anyhow::bail!(t(Msg::AuthRefusingOpenNonWebAuthorizationUrl));
    }
    // No cmd.exe, no `start`: a quoted URL there is still shell text — a `"` in
    // the metadata ends the quote and the remainder is parsed as arguments, and
    // a `%` pair expands to an environment value inside the quotes.
    // ShellExecuteW hands the string to the shell association directly, so
    // nothing is parsed and there is nothing to break out of.
    let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    // An instance handle above 32 is success; anything lower is an SE_ERR_* code.
    if result <= 32 {
        anyhow::bail!(t(Msg::CapNotOpenBrowserShellexecutewReturned {
            result: &result.to_string()
        }));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_command: i32,
    ) -> isize;
}

#[cfg(test)]
mod tests {
    use super::{
        base64_url_no_pad, login_github_oauth, parse_www_authenticate_resource_metadata,
        walk_candidates, well_known_metadata_urls, McpOAuthToken, McpTokenStore, Unreached,
    };

    #[test]
    fn github_flow_without_secret_signposts_the_discovery_flow() {
        // The bring-your-own GitHub-App flow legitimately needs a client secret;
        // when it's missing the error must POINT the user at the plain discovery
        // login (which needs no secret) instead of dead-ending. Bails before any
        // network/browser work, so this is a pure error-shape check.
        let err = login_github_oauth(
            "espressif-documentation",
            "cid",
            None,
            &[],
            std::path::Path::new("/nonexistent/tree"),
            &|_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("mcp login espressif-documentation"),
            "should signpost the discovery login: {err}"
        );
        assert!(
            err.contains("RFC 7591") || err.contains("dynamically"),
            "should mention dynamic registration: {err}"
        );
    }

    /// A host that never answers ends the walk. The remaining candidates are
    /// that same host on that same network, so walking them decides nothing and
    /// costs a connect timeout each — which, before the client had any timeout
    /// at all, is what made a sign-in with no network sit on 「认证」 for minutes
    /// with nothing to read.
    #[test]
    fn a_host_that_never_answers_ends_the_walk_at_once() {
        let candidates: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let mut tried: Vec<String> = Vec::new();
        let walked = walk_candidates("resource metadata", &candidates, |url| {
            tried.push(url.to_string());
            Err::<(), _>(Unreached::Unreachable(anyhow::anyhow!("no route to {url}")))
        });
        assert!(walked.is_err(), "连不上就该带着原因回去");
        assert_eq!(tried.len(), 1, "只试第一个,不是把三个都试完");
        assert_eq!(tried[0], "a");
    }

    /// Reaching the host and being told "not here" is the case the candidate
    /// list exists for: the document is served at one path shape out of several.
    #[test]
    fn a_host_that_answers_is_walked_past_to_the_next_shape() {
        let candidates: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let mut tried: Vec<String> = Vec::new();
        let walked = walk_candidates("resource metadata", &candidates, |url| {
            tried.push(url.to_string());
            match url {
                "c" => Ok(7),
                _ => Err(Unreached::Missing(anyhow::anyhow!("HTTP 404 at {url}"))),
            }
        });
        assert_eq!(walked.unwrap(), 7);
        assert_eq!(tried.len(), 3, "有应答就接着试下一个形状");
    }

    /// When no shape has it, the failure names the shape tried last — the one a
    /// person can compare against what their server actually serves.
    #[test]
    fn a_walk_that_matches_nothing_reports_the_last_candidate() {
        let candidates: Vec<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        let walked = walk_candidates("resource metadata", &candidates, |url| {
            Err::<(), _>(Unreached::Missing(anyhow::anyhow!("HTTP 404 at {url}")))
        });
        let error = format!("{:#}", walked.unwrap_err());
        assert!(error.contains("HTTP 404 at b"), "{error}");
    }

    #[test]
    fn well_known_urls_path_bearing_issuer_includes_rfc8414_insert_form() {
        // The espressif case: issuer/base has a `/docs` path. The RFC 8414 §3.1
        // insert form MUST be tried (it's the only one the server serves) and be
        // FIRST (spec-canonical), alongside the legacy append + origin-root.
        let urls = well_known_metadata_urls(
            "https://mcp.espressif.com/docs",
            "oauth-authorization-server",
        );
        assert_eq!(
            urls,
            vec![
                "https://mcp.espressif.com/.well-known/oauth-authorization-server/docs".to_string(),
                "https://mcp.espressif.com/docs/.well-known/oauth-authorization-server".to_string(),
                "https://mcp.espressif.com/.well-known/oauth-authorization-server".to_string(),
            ]
        );
        // Resource-metadata suffix gets the same treatment (the fallback path).
        assert!(well_known_metadata_urls(
            "https://mcp.espressif.com/docs",
            "oauth-protected-resource"
        )
        .contains(
            &"https://mcp.espressif.com/.well-known/oauth-protected-resource/docs".to_string()
        ));
    }

    #[test]
    fn well_known_urls_multi_segment_path_uses_full_path_and_is_well_formed() {
        // Multi-segment base (e.g. an endpoint URL used for the resource-metadata
        // fallback). We preserve the FULL path per RFC 9728 §3.1 — no dropped
        // segments, no double slashes. (The common case still comes via the exact
        // WWW-Authenticate `resource_metadata` URL, so this is a best-effort probe.)
        let urls = well_known_metadata_urls("https://host/api/v1/mcp", "oauth-protected-resource");
        assert_eq!(
            urls,
            vec![
                "https://host/.well-known/oauth-protected-resource/api/v1/mcp".to_string(),
                "https://host/api/v1/mcp/.well-known/oauth-protected-resource".to_string(),
                "https://host/.well-known/oauth-protected-resource".to_string(),
            ]
        );
        assert!(urls.iter().all(|u| !u.contains("//.well-known")
            && !u.contains(".well-known//")
            && u.matches("://").count() == 1));
        // A malformed base yields no candidates (caller turns this into an error).
        assert!(well_known_metadata_urls("not a url", "oauth-authorization-server").is_empty());
    }

    #[test]
    fn well_known_urls_pathless_issuer_collapses_to_origin_root() {
        // No path → the three shapes collapse to the single origin-root form, so
        // existing (path-less) servers see byte-identical behaviour.
        for base in ["https://mcp.example.com", "https://mcp.example.com/"] {
            assert_eq!(
                well_known_metadata_urls(base, "oauth-authorization-server"),
                vec!["https://mcp.example.com/.well-known/oauth-authorization-server".to_string()]
            );
        }
    }

    #[test]
    fn base64_url_omits_padding() {
        assert_eq!(base64_url_no_pad(b"abc"), "YWJj");
        assert_eq!(base64_url_no_pad(b"ab"), "YWI");
        assert_eq!(base64_url_no_pad(b"a"), "YQ");
    }

    #[test]
    fn www_authenticate_resource_metadata_is_parsed() {
        let header = r#"Bearer realm="mcp", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource""#;
        assert_eq!(
            parse_www_authenticate_resource_metadata(header).as_deref(),
            Some("https://mcp.example.com/.well-known/oauth-protected-resource")
        );
    }

    /// Servers that refresh at the same moment each keep the other's new token.
    #[test]
    fn tokens_saved_at_the_same_time_all_stay() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp_auth.toml");
        let token = |access: String| McpOAuthToken {
            provider: "p".into(),
            issuer: None,
            token_type: "Bearer".into(),
            access_token: access,
            refresh_token: None,
            expires_at: None,
            scopes: Vec::new(),
            resource: None,
            client_id: None,
            client_secret_env: None,
            token_endpoint: None,
        };
        std::thread::scope(|scope| {
            for server in 0..8 {
                let (path, token) = (path.clone(), &token);
                scope.spawn(move || {
                    let store = McpTokenStore::new(path);
                    for round in 0..10 {
                        store
                            .save_token(&format!("s{server}"), token(format!("{round}")))
                            .unwrap();
                    }
                });
            }
        });
        let store = McpTokenStore::new(path);
        for server in 0..8 {
            let saved = store.load_token(&format!("s{server}")).unwrap().unwrap();
            assert_eq!(saved.access_token, "9");
        }
    }

    #[test]
    fn token_store_round_trips_server_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp_auth.toml");
        let store = McpTokenStore::new(path.clone());
        let token = McpOAuthToken {
            provider: "github".to_string(),
            issuer: Some("https://github.com".to_string()),
            token_type: "Bearer".to_string(),
            access_token: "token".to_string(),
            refresh_token: None,
            expires_at: None,
            scopes: vec!["repo".to_string()],
            resource: Some("https://api.githubcopilot.com/mcp/".to_string()),
            client_id: Some("client".to_string()),
            client_secret_env: None,
            token_endpoint: Some("https://github.com/login/oauth/access_token".to_string()),
        };
        store.save_token("github", token).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "new OAuth token stores must be private");

            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }

        let loaded = store.load_token("github").unwrap().unwrap();
        assert_eq!(loaded.provider, "github");
        assert_eq!(loaded.access_token, "token");
        assert_eq!(loaded.scopes, vec!["repo"]);
        assert!(store.delete_token("github").unwrap());
        assert!(store.load_token("github").unwrap().is_none());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o600,
                "rewriting an existing OAuth token store must tighten its permissions"
            );
        }
    }

    /// A login waiting on a browser gives up when its owner says to.
    ///
    /// The wait for the callback is the one step of a login with no natural end:
    /// a person who closes the tab never comes back. Whoever runs a login beside
    /// other work has to be able to end it, or a shutdown waits on that tab.
    #[test]
    fn a_login_waiting_on_the_browser_ends_when_it_is_cancelled() {
        use super::{accept_callback, McpOAuthLoginStop};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let stop = McpOAuthLoginStop {
            cancel: Arc::new(AtomicBool::new(false)),
            timeout: Duration::from_secs(60),
        };
        let flag = Arc::clone(&stop.cancel);
        let raiser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let error = accept_callback(&listener, Some(&stop))
            .expect_err("nobody came back, and the wait was cancelled");
        raiser.join().unwrap();
        assert!(
            error.to_string().contains("cancelled"),
            "the reason says it was cancelled: {error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "it ended soon after the flag, not at the timeout: {:?}",
            started.elapsed()
        );
    }

    /// And when nobody cancels it, the browser gets a bounded time.
    #[test]
    fn a_login_waiting_on_the_browser_times_out() {
        use super::{accept_callback, McpOAuthLoginStop};
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use std::time::Duration;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let stop = McpOAuthLoginStop {
            cancel: Arc::new(AtomicBool::new(false)),
            timeout: Duration::from_millis(300),
        };
        let error = accept_callback(&listener, Some(&stop))
            .expect_err("nobody came back within the timeout");
        assert!(
            error.to_string().contains("timed out"),
            "the reason says it timed out: {error}"
        );
    }

    /// A browser that does come back is still accepted while the wait is
    /// stoppable — the poll must not turn a real callback away.
    #[test]
    fn a_stoppable_wait_still_takes_the_callback() {
        use super::{await_oauth_callback, McpOAuthLoginStop};
        use std::io::Write;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use std::time::Duration;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let browser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream
                .write_all(b"GET /callback?code=c0de&state=s7 HTTP/1.1\r\nHost: x\r\n\r\n")
                .unwrap();
        });
        let stop = McpOAuthLoginStop {
            cancel: Arc::new(AtomicBool::new(false)),
            timeout: Duration::from_secs(10),
        };
        let (code, state) = await_oauth_callback(listener, Some(&stop)).unwrap();
        browser.join().unwrap();
        assert_eq!((code.as_str(), state.as_str()), ("c0de", "s7"));
    }

    /// A GitHub-provider server takes its client id from the environment, the way
    /// `atomcode mcp login` does when none is given; any other server leaves it to
    /// discovery.
    #[test]
    #[serial_test::serial(github_mcp_client_id)]
    fn the_github_client_id_comes_from_the_environment_for_a_github_server_only() {
        use super::McpOAuthLoginOptions;
        use crate::mcp::config::{
            McpConfigSource, McpHttpAuthConfig, McpOAuthConfig, McpServerConfig, McpTransportConfig,
        };

        let server = |provider: Option<&str>| McpServerConfig {
            name: "gh".into(),
            config: McpTransportConfig::Http {
                url: "https://example.invalid/mcp".into(),
                headers: Default::default(),
                auth: Some(McpHttpAuthConfig::OAuth(McpOAuthConfig {
                    provider: provider.map(str::to_string),
                    ..Default::default()
                })),
                timeout_ms: None,
            },
            disabled: false,
            trust: false,
            auto_approve: Vec::new(),
            team_read_only_tools: Default::default(),
            allowed_tools: None,
            required_experimental_capabilities: Default::default(),
            source: McpConfigSource::User,
        };
        std::env::set_var("ATOMCODE_GITHUB_MCP_CLIENT_ID", "gh-client");
        let github = McpOAuthLoginOptions::for_server(&server(Some("github")));
        let other = McpOAuthLoginOptions::for_server(&server(None));
        std::env::remove_var("ATOMCODE_GITHUB_MCP_CLIENT_ID");
        assert_eq!(github.client_id.as_deref(), Some("gh-client"));
        assert_eq!(other.client_id, None);
    }

    /// This module never writes to the terminal itself.
    ///
    /// A login runs inside `atomcode --tui` too, where this process's stdout is
    /// the full-screen UI: a `println!` of the authorization URL landed on top
    /// of whatever was drawn there, staggered by raw mode and left behind by a
    /// renderer that only repaints what it changed — at exactly the moment the
    /// person needed to copy that URL. Where the URL goes is the caller's
    /// (`announce`). Read off the source rather than by capturing output: the
    /// print sits after network discovery, which a test cannot reach offline.
    #[test]
    fn a_login_leaves_the_terminal_to_its_caller() {
        let source = include_str!("oauth.rs");
        let body = source
            .split("#[cfg(test)]")
            .next()
            .expect("the module has a body before its tests");
        for forbidden in [
            "println!",
            "print!(",
            "eprintln!",
            "eprint!(",
            "stdout()",
            "stderr()",
        ] {
            assert!(
                !body.contains(forbidden),
                "oauth.rs writes to the terminal itself (`{forbidden}`); hand the text to `announce`"
            );
        }
    }

    /// A server with no dynamic registration is told where *it* is configured.
    ///
    /// The message used to say "your .mcp.json" for every server — including one
    /// in the user file, which has no `.mcp.json`, and one a client injected,
    /// which has no file at all. A person followed it to the wrong place.
    #[test]
    fn a_server_without_dynamic_registration_is_told_where_it_is_configured() {
        use super::{register_oauth_client, AuthorizationServerMetadata};
        use crate::mcp::config::{
            McpConfigSource, McpHttpAuthConfig, McpOAuthConfig, McpServerConfig, McpTransportConfig,
        };

        let server = |source| McpServerConfig {
            name: "github".into(),
            config: McpTransportConfig::Http {
                url: "https://api.githubcopilot.com/mcp/".into(),
                headers: Default::default(),
                auth: Some(McpHttpAuthConfig::OAuth(McpOAuthConfig::default())),
                timeout_ms: None,
            },
            disabled: false,
            trust: false,
            auto_approve: Vec::new(),
            team_read_only_tools: Default::default(),
            allowed_tools: None,
            required_experimental_capabilities: Default::default(),
            source,
        };
        let metadata: AuthorizationServerMetadata = serde_json::from_value(serde_json::json!({
            "authorization_endpoint": "https://github.com/login/oauth/authorize",
            "token_endpoint": "https://github.com/login/oauth/access_token"
        }))
        .unwrap();
        let client = reqwest::blocking::Client::new();
        let said = |source| {
            register_oauth_client(
                &client,
                &metadata,
                "http://127.0.0.1:1/callback",
                &server(source),
                std::path::Path::new("/the/user/tree"),
            )
            .map(|_| ())
            .expect_err("no registration endpoint")
            .to_string()
        };

        let user = said(McpConfigSource::User);
        let user_file = std::path::Path::new("/the/user/tree").join("mcp.json");
        assert!(
            user.contains(&user_file.display().to_string()),
            "a user-level server is pointed at the user file: {user}"
        );
        assert!(
            user.contains("\"client_id\"") && user.contains("\"client_secret_env\""),
            "with the lines to add: {user}"
        );
        assert!(user.contains("\"github\""), "for this server: {user}");

        let project = said(McpConfigSource::Project);
        assert!(
            project.contains(".mcp.json at the project root"),
            "a project server is pointed at the project file: {project}"
        );
        assert!(
            !project.contains(&user_file.display().to_string()),
            "and not at the user one: {project}"
        );

        let driver = said(McpConfigSource::Driver);
        assert!(
            !driver.contains("mcp.json"),
            "a server a client supplied has no file to point at: {driver}"
        );
    }
}
