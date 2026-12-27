//! AtomGit REST tools (L1): an async `AtomgitClient` + serde models backing the
//! `atomgit_repo` / `atomgit_pr` / `atomgit_issue` / `atomgit_api` agent tools.
//!
//! # Layering & auth
//!
//! The host injects a [`TokenProvider`]. [`LiveTokenProvider`] uses
//! `atomcode_auth` to read or refresh the token for each logical request.
//! [`StaticTokenProvider`] allows the host to prefetch a token off the async
//! runtime. Credentials stay out of tool arguments.
//!
//! # API contract
//!
//! Mirrors the `ag-cli` tool: base `https://api.atomgit.com/api/v5`, plain
//! `Authorization: Bearer <token>` on every endpoint. AtomGit's gate rejects the
//! default reqwest UA, so a custom UA (e.g. `atomcode/<ver>`) is required — supplied
//! via [`AtomgitConfig::user_agent`].

pub mod client;
pub(crate) mod comments;
pub mod issue;
pub mod models;
pub mod pr;
pub mod push_label_mw;
pub mod remote;
pub mod repo;

pub use client::AtomgitClient;

use std::sync::Arc;

/// The filters of a list that were given a value; an empty one means none.
pub(crate) fn given<'a>(filters: &[(&'a str, Option<String>)]) -> Vec<(&'a str, String)> {
    let set = |value: &String| !value.trim().is_empty();
    filters
        .iter()
        .filter_map(|(name, value)| Some((*name, value.clone().filter(set)?)))
        .collect()
}

/// AtomGit's production API base. The embedder may override via [`AtomgitConfig`].
pub const DEFAULT_BASE_URL: &str = "https://api.atomgit.com/api/v5";

/// Supplies a currently valid OAuth bearer token. Kept dyn-compatible so the client
/// can hold `Arc<dyn TokenProvider>`.
pub trait TokenProvider: Send + Sync {
    /// Return a valid bearer token, refreshing if needed. `Err` is a user-facing
    /// message (e.g. "not logged in — run `atomcode login`").
    fn token(&self) -> Result<String, String>;
}

/// Construction inputs for [`AtomgitClient`].
pub struct AtomgitConfig {
    /// API base, no trailing slash. Defaults to [`DEFAULT_BASE_URL`].
    pub base_url: String,
    /// User-Agent header (AtomGit rejects the default reqwest UA).
    pub user_agent: String,
    /// Token source (see [`TokenProvider`]).
    pub token: Arc<dyn TokenProvider>,
}

/// Live token provider — reads/refreshes the OAuth token from auth.toml.
/// NOTE: `token()` is sync and (rarely) does network I/O on refresh; callers on
/// the hot async path should prefer prefetching via spawn_blocking + StaticTokenProvider.
pub struct LiveTokenProvider {
    /// The user tree whose `auth.toml` holds the login.
    user_dir: std::path::PathBuf,
}

impl LiveTokenProvider {
    pub fn new(user_dir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            user_dir: user_dir.into(),
        }
    }
}

impl TokenProvider for LiveTokenProvider {
    fn token(&self) -> Result<String, String> {
        atomcode_auth::oauth::get_valid_token(&self.user_dir).map_err(|e| format!("{e:#}"))
    }
}

/// A pre-fetched, fixed token (used by the push-label middleware, which fetches
/// once via spawn_blocking so `token()` never blocks the runtime).
pub struct StaticTokenProvider(pub String);
impl TokenProvider for StaticTokenProvider {
    fn token(&self) -> Result<String, String> {
        Ok(self.0.clone())
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::TokenProvider;
    /// A fixed token, for tests.
    pub struct StaticToken(pub &'static str);
    impl TokenProvider for StaticToken {
        fn token(&self) -> Result<String, String> {
            Ok(self.0.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::StaticToken;
    use super::TokenProvider;

    #[test]
    fn static_token_returns_its_value() {
        assert_eq!(StaticToken("abc").token().unwrap(), "abc");
    }
}
