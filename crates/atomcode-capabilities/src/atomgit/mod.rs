//! AtomGit REST tools (L1): an async `AtomgitClient` + serde models backing the
//! `atomgit_repo` / `atomgit_pr` / `atomgit_issue` / `atomgit_api` agent tools.
//!
//! # Layering & auth
//!
//! The host injects a [`TokenProvider`]. [`LiveTokenProvider`] uses
//! `atomcode_auth` to read or refresh the token for each logical request, and to get
//! another when the platform refuses it. Credentials stay out of tool arguments.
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

use atomcode_auth::oauth;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
/// can hold `Arc<dyn TokenProvider>`. Both methods may block; the client calls them off
/// the async runtime.
pub trait TokenProvider: Send + Sync {
    /// Return a valid bearer token, refreshing if needed. `Err` is a user-facing
    /// message (e.g. "not logged in — run `atomcode login`").
    fn token(&self) -> Result<String, String>;

    /// Another token, after the platform answered 401 to `refused`. `None` when there is
    /// none to be had without signing in again; `Err` when it may work later.
    fn renew(&self, refused: &str) -> Result<Option<String>, String> {
        let _ = refused;
        Ok(None)
    }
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

/// How long a token just renewed is not renewed again.
const RENEWED_FOR: Duration = Duration::from_secs(600);

/// Live token provider — reads/refreshes the OAuth token from auth.toml.
pub struct LiveTokenProvider {
    /// The user tree whose `auth.toml` holds the login.
    user_dir: std::path::PathBuf,
    /// The last token [`renew`](TokenProvider::renew) gave, and when.
    renewed: Mutex<Option<(String, Instant)>>,
}

impl LiveTokenProvider {
    pub fn new(user_dir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            user_dir: user_dir.into(),
            renewed: Mutex::default(),
        }
    }
}

impl TokenProvider for LiveTokenProvider {
    fn token(&self) -> Result<String, String> {
        oauth::get_valid_token(&self.user_dir).map_err(|e| format!("{e:#}"))
    }

    /// The stored login may be refused before its time, as when it was replaced or revoked
    /// elsewhere. Model requests renew it then, and so do these.
    fn renew(&self, refused: &str) -> Result<Option<String>, String> {
        let mut renewed = self.renewed.lock().unwrap_or_else(|p| p.into_inner());
        // Refused right after it was issued, it is not the token that is wrong, and every
        // further one would take the login from the other windows that share it.
        let fresh =
            |(token, at): &(String, Instant)| token == refused && at.elapsed() < RENEWED_FOR;
        if renewed.as_ref().is_some_and(fresh) {
            return Ok(None);
        }
        let Some(mut auth) = oauth::get_stored_auth(&self.user_dir) else {
            return Ok(None);
        };
        auth.access_token = refused.to_string();
        match oauth::refresh_access_token(&self.user_dir, &auth) {
            Ok(auth) if auth.access_token.trim().is_empty() => Ok(None),
            Ok(auth) => {
                *renewed = Some((auth.access_token.clone(), Instant::now()));
                Ok(Some(auth.access_token))
            }
            Err(error) => {
                // For the log only: it may quote what the login service answered.
                tracing::warn!("atomgit: the refused login could not be renewed: {error:#}");
                match oauth::classify_auth_recovery_error(&error) {
                    oauth::AuthRecoveryFailureKind::ReauthenticationRequired => Ok(None),
                    _ => Err("the login service did not answer as expected".to_string()),
                }
            }
        }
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
    use super::{oauth, LiveTokenProvider, TokenProvider};

    fn login(token: &str) -> oauth::AuthInfo {
        oauth::AuthInfo {
            access_token: token.into(),
            refresh_token: None,
            token_type: "bearer".into(),
            expires_in: None,
            created_at: 1,
            user: oauth::UserInfo {
                id: "user-1".into(),
                username: "tester".into(),
                name: None,
                email: None,
                avatar_url: None,
            },
        }
    }

    /// Another window renewed the login: that one is taken, and nothing is asked of the
    /// login service. A token just taken is not renewed again.
    #[test]
    fn a_refused_login_is_replaced_by_the_one_stored_since() {
        let tree = tempfile::tempdir().unwrap();
        let tokens = LiveTokenProvider::new(tree.path());
        assert_eq!(tokens.renew("old"), Ok(None), "there is no login at all");
        oauth::save_auth(tree.path(), &login("new")).unwrap();
        assert_eq!(tokens.renew("old"), Ok(Some("new".into())));
        assert_eq!(tokens.renew("new"), Ok(None));
        oauth::save_auth(tree.path(), &login("newer")).unwrap();
        assert_eq!(tokens.renew("old"), Ok(Some("newer".into())));
    }

    /// Without a refresh token only signing in helps.
    #[test]
    fn a_login_that_cannot_be_renewed_asks_for_a_new_one() {
        let tree = tempfile::tempdir().unwrap();
        oauth::save_auth(tree.path(), &login("old")).unwrap();
        assert_eq!(LiveTokenProvider::new(tree.path()).renew("old"), Ok(None));
    }
}
