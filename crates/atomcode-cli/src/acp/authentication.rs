use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use agent_client_protocol::{Error, RequestCancellation};
use tokio::sync::Mutex;

pub(super) const METHOD: &str = "codingplan";
pub(super) const NAME: &str = "AtomGit CodingPlan";
pub(super) const DESCRIPTION: &str = "Sign in to CodingPlan in your browser.";

/// The CLI owns the account store. Both protocol versions share the same
/// operation lock and read the stored account again when opening a session.
pub struct Authentication {
    executable: PathBuf,
    config_path: PathBuf,
    user_dir: PathBuf,
    operation: Mutex<()>,
}

impl Authentication {
    pub fn new(executable: PathBuf, config_path: PathBuf, user_dir: PathBuf) -> Self {
        Self {
            executable,
            config_path,
            user_dir,
            operation: Mutex::new(()),
        }
    }

    pub(super) fn check_session(
        &self,
        base_url: &str,
        needs_configuration: bool,
    ) -> Result<(), Error> {
        if needs_configuration {
            return Err(Error::auth_required());
        }
        if atomcode_auth::gateway_crypto::is_atomgit_gateway(base_url)
            && !has_login(&self.user_dir)?
        {
            return Err(Error::auth_required());
        }
        Ok(())
    }

    pub(super) async fn login(
        &self,
        method: &str,
        cancellation: RequestCancellation,
    ) -> Result<(), Error> {
        if method != METHOD {
            return Err(Error::invalid_params().data("Unknown authentication method"));
        }
        let _operation = self.operation.try_lock().map_err(|_| {
            Error::invalid_params().data("An authentication operation is already running")
        })?;
        if cancellation.is_cancelled() {
            return Err(Error::request_cancelled());
        }
        // The shared interactive login writes to stdout. Run it away from
        // the JSON-RPC stream and keep OAuth details out of the IDE logs.
        let mut child = tokio::process::Command::new(&self.executable)
            .arg("--config")
            .arg(&self.config_path)
            .arg("__acp-login")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| internal("Could not start CodingPlan sign-in"))?;
        let status = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                let _ = child.kill().await;
                return Err(Error::request_cancelled());
            }
            result = child.wait() => result.map_err(|_| internal("Could not wait for CodingPlan sign-in"))?,
        };
        if status.success() && has_login(&self.user_dir)? {
            Ok(())
        } else {
            Err(internal(
                "CodingPlan sign-in did not complete. Check the browser or run atomcode login.",
            ))
        }
    }

    pub(super) async fn logout(self: &Arc<Self>) -> Result<(), Error> {
        let authentication = self.clone();
        tokio::task::spawn_blocking(move || {
            let _operation = authentication.operation.try_lock().map_err(|_| {
                Error::invalid_params().data("An authentication operation is already running")
            })?;
            atomcode_auth::logout(&authentication.user_dir)
                .map_err(|_| internal("Could not clear the stored login"))
        })
        .await
        .map_err(|_| internal("Could not complete sign-out"))?
    }
}

fn has_login(user_dir: &Path) -> Result<bool, Error> {
    atomcode_auth::get_stored_auth_checked(user_dir)
        .map(|stored| {
            stored.is_some_and(|auth| {
                !auth.access_token.trim().is_empty() && !auth.user.id.trim().is_empty()
            })
        })
        .map_err(|_| internal("Could not read the stored CodingPlan login"))
}

fn internal(message: &str) -> Error {
    agent_client_protocol::util::internal_error(message)
}
