//! User-owned Git authentication setup and safe local diagnostics.
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use clap::Subcommand;

use atomcode_auth::git_ssh::RegistrationStatus;
use atomcode_i18n::product::{t, Msg};
use serde::Serialize;
use tokio::process::Command;

#[derive(Subcommand)]
pub enum GitAuthCli {
    /// Save a key passphrase in the OS keyring after loading it into the existing agent.
    Remember {
        #[arg(long)]
        key: PathBuf,
        /// Optional agent lifetime in seconds; omitted follows the agent default.
        #[arg(long, value_parser = clap::value_parser!(u32).range(60..=86400))]
        lifetime: Option<u32>,
    },
    /// Load all registered keys from an already-unlocked OS keyring; never ask for passwords.
    Unlock,
    /// Disable automatic loading and delete the saved passphrase (loaded agent keys remain).
    Forget {
        #[arg(long)]
        key: PathBuf,
    },
    /// Inspect this process's SSH agent and Git helper settings without authenticating.
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum AgentStatus {
    IdentitiesLoaded,
    NoIdentities,
    Unavailable,
    ProbeFailed,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum HelperStatus {
    SettingPresent,
    NoSetting,
    ProbeFailed,
}

#[derive(Serialize)]
struct Report {
    ssh_auth_sock_inherited: bool,
    ssh_agent: AgentStatus,
    credential_helper: HelperStatus,
    remote_authentication_verified: bool,
    #[serde(flatten)]
    registrations: RegistrationStatus,
}

// Discard BOTH streams: helper configuration can contain embedded secrets and
// ssh-add prints key identities. Only exit status is needed. Dropping a timed-out
// child kills it; these probes do not invoke helpers, SSH connections or shells.
async fn probe(command: &mut Command) -> Option<i32> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    tokio::time::timeout(Duration::from_secs(5), command.status())
        .await
        .ok()?
        .ok()?
        .code()
}

fn agent_status(code: Option<i32>) -> AgentStatus {
    match code {
        Some(0) => AgentStatus::IdentitiesLoaded,
        Some(1) => AgentStatus::NoIdentities,
        Some(2) => AgentStatus::Unavailable,
        _ => AgentStatus::ProbeFailed,
    }
}

fn helper_status(code: Option<i32>) -> HelperStatus {
    match code {
        Some(0) => HelperStatus::SettingPresent,
        Some(1) => HelperStatus::NoSetting,
        _ => HelperStatus::ProbeFailed,
    }
}

async fn inspect(cwd: &Path, root: &Path) -> anyhow::Result<Report> {
    let mut agent = Command::new("ssh-add");
    agent.arg("-l").current_dir(cwd);
    let mut git = Command::new("git");
    git.current_dir(cwd).args([
        "config",
        "--name-only",
        "--get-regexp",
        r"^credential(\..*)?\.helper$",
    ]);
    let root = root.to_path_buf();
    let (agent, helper, registrations) = tokio::join!(
        probe(&mut agent),
        probe(&mut git),
        tokio::task::spawn_blocking(move || atomcode_auth::git_ssh::registration_status(&root)),
    );
    Ok(Report {
        ssh_auth_sock_inherited: std::env::var_os("SSH_AUTH_SOCK").is_some(),
        ssh_agent: agent_status(agent),
        credential_helper: helper_status(helper),
        remote_authentication_verified: false,
        registrations: registrations??,
    })
}

fn registration_text(status: &RegistrationStatus) -> String {
    t(Msg::GitAuthRegistered {
        registered: status.registered_keys,
        pending_cleanup: status.pending_cleanup,
        missing: status.missing_credentials,
        unavailable: status.unavailable_credentials,
    })
    .into_owned()
}

/// The one refusal a person can act on, in their language.
pub(crate) fn in_words(error: anyhow::Error) -> anyhow::Error {
    if error.is::<atomcode_auth::git_ssh::AgentUnidentified>() {
        return anyhow::anyhow!(t(Msg::GitAuthAgentUnidentified).into_owned());
    }
    error
}

pub(crate) async fn status_text(root: &Path) -> anyhow::Result<String> {
    let report = inspect(&std::env::current_dir()?, root).await?;
    Ok(format!(
        "{}\n{}\n{}\n{}",
        atomcode_i18n::product::t(atomcode_i18n::product::Msg::GitAuthSshAgent {
            // snake_case, not Debug: a PascalCase enum name inside a localized
            // sentence reads as English machine noise in the zh output.
            agent: match report.ssh_agent {
                AgentStatus::IdentitiesLoaded => "identities_loaded",
                AgentStatus::NoIdentities => "no_identities",
                AgentStatus::Unavailable => "unavailable",
                AgentStatus::ProbeFailed => "probe_failed",
            },
        }),
        atomcode_i18n::product::t(atomcode_i18n::product::Msg::GitAuthCredHelper {
            helper: match report.credential_helper {
                HelperStatus::SettingPresent => "setting_present",
                HelperStatus::NoSetting => "no_setting",
                HelperStatus::ProbeFailed => "probe_failed",
            },
        }),
        registration_text(&report.registrations),
        atomcode_i18n::product::t(atomcode_i18n::product::Msg::GitAuthLocalOnly)
    ))
}

pub async fn handle(command: GitAuthCli) -> anyhow::Result<()> {
    let root = atomcode_coding::config::product_dirs_from_env()
        .user()
        .to_path_buf();
    match command {
        GitAuthCli::Remember { key, lifetime } => {
            use std::io::IsTerminal;
            anyhow::ensure!(
                std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
                "{}",
                t(Msg::GitAuthRememberTerminalOnly)
            );
            let secret = zeroize::Zeroizing::new(rpassword::prompt_password(t(
                Msg::GitAuthPassphrasePrompt,
            ))?);
            tokio::task::spawn_blocking(move || {
                atomcode_auth::git_ssh::remember(&root, &key, lifetime, secret)
            })
            .await?
            .map_err(in_words)?;
            println!("{}", t(Msg::GitAuthRemembered));
        }
        GitAuthCli::Unlock => {
            let executable = std::env::current_exe()?;
            let count = tokio::task::spawn_blocking(move || {
                atomcode_auth::git_ssh::unlock_registered(&root, &executable)
            })
            .await??;
            println!("{}", t(Msg::GitAuthLoaded { count }));
        }
        GitAuthCli::Forget { key } => {
            tokio::task::spawn_blocking(move || atomcode_auth::git_ssh::forget(&root, &key))
                .await??;
            println!("{}", t(Msg::GitAuthForgotten));
        }
        GitAuthCli::Status { json } => {
            let report = inspect(&std::env::current_dir()?, &root).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "{}",
                    t(Msg::GitAuthSshAgent {
                        agent: match report.ssh_agent {
                            AgentStatus::IdentitiesLoaded => "identities_loaded",
                            AgentStatus::NoIdentities => "no_identities",
                            AgentStatus::Unavailable => "unavailable",
                            AgentStatus::ProbeFailed => "probe_failed",
                        },
                    })
                );
                println!("{}", registration_text(&report.registrations));
                println!(
                    "{}",
                    t(Msg::GitAuthSockInherited {
                        inherited: &report.ssh_auth_sock_inherited.to_string(),
                    })
                );
                println!(
                    "{}",
                    t(Msg::GitAuthCredHelper {
                        helper: &format!("{:?}", report.credential_helper),
                    })
                );
                println!("{}", t(Msg::GitAuthLocalOnly));
                println!("{}", t(Msg::GitAuthHelperCaveat));
                println!("{}", t(Msg::GitAuthUnattendedSsh));
                println!("{}", t(Msg::GitAuthHttpsAdvice));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_do_not_confuse_missing_agents_with_empty_agents() {
        assert!(matches!(
            agent_status(Some(0)),
            AgentStatus::IdentitiesLoaded
        ));
        assert!(matches!(agent_status(Some(1)), AgentStatus::NoIdentities));
        assert!(matches!(agent_status(Some(2)), AgentStatus::Unavailable));
        assert!(matches!(agent_status(None), AgentStatus::ProbeFailed));
        assert!(matches!(
            helper_status(Some(0)),
            HelperStatus::SettingPresent
        ));
        assert!(matches!(helper_status(Some(1)), HelperStatus::NoSetting));
        assert!(matches!(
            helper_status(Some(128)),
            HelperStatus::ProbeFailed
        ));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn probes_report_spawn_failure() {
        let mut missing = Command::new("atomcode-auth-probe-nonexistent-command");
        assert_eq!(probe(&mut missing).await, None);
    }
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_stalled_probe_has_a_deadline() {
        let start = tokio::time::Instant::now();
        let mut command = Command::new("sleep");
        command.arg("30");
        assert_eq!(probe(&mut command).await, None);
        assert!(start.elapsed() >= Duration::from_secs(5));
    }

    #[test]
    fn status_is_not_a_remote_authentication_claim() {
        let report = Report {
            ssh_auth_sock_inherited: true,
            ssh_agent: AgentStatus::IdentitiesLoaded,
            credential_helper: HelperStatus::SettingPresent,
            remote_authentication_verified: false,
            registrations: RegistrationStatus::default(),
        };
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(value["remote_authentication_verified"], false);
        assert_eq!(value["credential_helper"], "setting_present");
    }
}
