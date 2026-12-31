use std::sync::Arc;

use atomcode_auth::gateway_crypto::{self, SignInput};
use atomcode_auth::oauth::{
    classify_auth_recovery_error, get_stored_auth, get_valid_auth_session,
    recover_auth_after_unauthorized, AuthRecoveryFailureKind,
};

use super::{RequestSigner, RequestSigningError, SignedAuth};

struct AtomGitRequestSigner {
    path: String,
    /// The user tree whose `auth.toml` holds the login.
    user_dir: std::path::PathBuf,
}

#[async_trait::async_trait]
impl RequestSigner for AtomGitRequestSigner {
    fn sign(&self, body: &[u8]) -> Result<SignedAuth, RequestSigningError> {
        let auth = get_valid_auth_session(&self.user_dir).map_err(|error| {
            match classify_auth_recovery_error(&error) {
                // An unreachable broker is worth another attempt; anything else
                // about the stored login needs the person.
                AuthRecoveryFailureKind::Transient => {
                    RequestSigningError::RecoveryTransient(format!("{error:#}"))
                }
                AuthRecoveryFailureKind::ReauthenticationRequired => {
                    RequestSigningError::ReauthenticationRequired(format!("{error:#}"))
                }
                AuthRecoveryFailureKind::Local => {
                    RequestSigningError::CredentialsUnavailable(format!("{error:#}"))
                }
            }
        })?;
        let mut nonce = [0u8; 16];
        getrandom::getrandom(&mut nonce).map_err(|error| {
            RequestSigningError::SigningFailed(format!("secure nonce generation failed: {error}"))
        })?;
        let timestamp_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let headers = gateway_crypto::signer()
            .sign(SignInput {
                method: "POST",
                path: &self.path,
                body,
                oauth_token: &auth.access_token,
                user_id: &auth.user_id,
                timestamp_unix,
                nonce,
            })
            .map_err(|error| RequestSigningError::SigningFailed(error.to_string()))?
            .headers
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect();
        Ok(SignedAuth {
            bearer: Some(auth.access_token),
            headers,
            account_id: Some(auth.user_id),
        })
    }

    async fn recover_unauthorized(
        &self,
        rejected: &SignedAuth,
    ) -> Result<bool, RequestSigningError> {
        let rejected_token = rejected.bearer.clone().ok_or_else(|| {
            RequestSigningError::CredentialsUnavailable(
                "AtomGit gateway rejected a request without an OAuth token".to_string(),
            )
        })?;
        let expected_user_id = rejected.account_id.clone().ok_or_else(|| {
            RequestSigningError::CredentialsUnavailable(
                "AtomGit gateway auth identity is unavailable".to_string(),
            )
        })?;
        let user_dir = self.user_dir.clone();
        tokio::task::spawn_blocking(move || {
            recover_auth_after_unauthorized(&user_dir, &rejected_token, &expected_user_id)
        })
        .await
        .map_err(|error| {
            RequestSigningError::SigningFailed(format!(
                "authentication recovery task failed: {error}"
            ))
        })?
        .map(|_| true)
        .map_err(|error| match classify_auth_recovery_error(&error) {
            AuthRecoveryFailureKind::Transient => {
                RequestSigningError::RecoveryTransient(error.to_string())
            }
            AuthRecoveryFailureKind::ReauthenticationRequired => {
                RequestSigningError::ReauthenticationRequired(error.to_string())
            }
            AuthRecoveryFailureKind::Local => RequestSigningError::SigningFailed(error.to_string()),
        })
    }
}

/// `user_dir` is the user tree whose `auth.toml` holds the login.
pub fn atomgit_request_signer(
    base_url: &str,
    user_dir: &std::path::Path,
) -> Result<Arc<dyn RequestSigner>, String> {
    let auth = get_stored_auth(user_dir)
        .ok_or_else(|| "AtomGit gateway requires login — run `/login` first".to_string())?;
    if auth.user.id.is_empty() || auth.access_token.is_empty() {
        return Err("AtomGit gateway requires login — run `/login` first".to_string());
    }
    Ok(Arc::new(AtomGitRequestSigner {
        path: gateway_crypto::canonical_chat_completions_path(base_url),
        user_dir: user_dir.to_path_buf(),
    }))
}

pub use gateway_crypto::{is_atomgit_gateway, signer_available};

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_auth::oauth::{logout, save_auth, AuthInfo, UserInfo};

    fn auth(user_id: &str, token: &str) -> AuthInfo {
        AuthInfo {
            access_token: token.into(),
            refresh_token: None,
            token_type: "bearer".into(),
            expires_in: None,
            created_at: 1,
            user: UserInfo {
                id: user_id.into(),
                username: "tester".into(),
                name: None,
                email: None,
                avatar_url: None,
            },
        }
    }

    #[test]
    fn signer_does_not_reuse_cached_credentials_after_logout() {
        let tree = tempfile::tempdir().unwrap();
        let tree = tree.path();
        save_auth(tree, &auth("user-1", "token-1")).unwrap();
        let signer = atomgit_request_signer("https://api.atomgit.com/v1", tree).unwrap();

        logout(tree).unwrap();

        let error = signer.sign(b"{}").unwrap_err();
        assert!(matches!(
            error,
            super::super::RequestSigningError::CredentialsUnavailable(_)
        ));
    }

    #[test]
    fn existing_signer_uses_replacement_auth_snapshot() {
        let tree = tempfile::tempdir().unwrap();
        let tree = tree.path();
        save_auth(tree, &auth("user-1", "token-1")).unwrap();
        let signer = atomgit_request_signer("https://api.atomgit.com/v1", tree).unwrap();

        save_auth(tree, &auth("user-2", "token-2")).unwrap();

        match signer.sign(b"{}") {
            Ok(signed) => assert_eq!(signed.bearer.as_deref(), Some("token-2")),
            Err(RequestSigningError::SigningFailed(_)) if !signer_available() => {}
            Err(error) => panic!("replacement credentials were not accepted: {error}"),
        }
    }
}
