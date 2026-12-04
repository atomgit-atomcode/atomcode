//! The CLI's host wiring: the shared adapter, plus the process-local services
//! it asks for.
//!
//! The adapter itself lived here until it moved to `atomcode-runtime-host` so
//! the daemon could embed it (the daemon cannot depend on the CLI). What stays
//! in this binary is exactly what only a terminal host can supply: the sharing
//! layers (`/webui`, `/sync`, `/app`), the browser setup command, the settings
//! file's language switch, and the catalog resume preparation from the daemon.
//!
//! A front end still sees only [`atomcode_host_api::HostConnection`]; this
//! module is reached by the binary that runs the host.

// The adapter's own names are re-exported one by one rather than with a glob:
// three of them (`connect`, `connect_screen`, `attach`) are wrapped below to
// inject this binary's services. A glob would put the same names in the
// namespace twice, and the wrappers would shadow the glob — so deleting one
// would silently fall back to the adapter's version, which injects nothing,
// and a missing service is a panic rather than a half-working screen.
pub use atomcode_runtime_host::{
    find_switchable_entry, notify_stop_reason, readiness_for, refused, resume_working_dir,
    scan_session_catalog, unique_stored_entry, ConfigFingerprintChange, HostConfig, Identity,
    RuntimeControl,
};

use std::sync::Arc;

use async_trait::async_trait;
use atomcode_capabilities::ProductDirs;
use atomcode_coding::runtime::{SequencedRuntimeEvent, UserInput};
use atomcode_host_api::{BrowserAction, HostError};
use atomcode_runtime_host::{HostServices, Live, PreparedResume};

/// The CLI's implementation of the adapter's process services.
struct CliServices;

#[async_trait]
impl HostServices for CliServices {
    fn remember_live(&self, control: Arc<dyn Live>) {
        // 共享(`/webui` / `/sync` / `/app`)要的是这个 runtime 的句柄,而句柄不在
        // 宿主契约里——它是产品的东西。接上时交给那一层,它自己判断现在共享没有。
        crate::tui_share::remember(control);
    }

    fn publish_live(&self, runtime_id: usize, event: &SequencedRuntimeEvent) {
        crate::tui_share::publish_from(runtime_id, event);
    }

    fn echo_local_input(&self, input: &UserInput) {
        crate::tui_share::echo_local_input(input);
    }

    fn stop_all_sharing(&self) -> bool {
        crate::tui_share::stop_all_sharing()
    }

    fn apply_language(&self, value: &str) {
        crate::tui_settings::apply_language(value);
    }

    async fn browser(
        &self,
        dirs: &ProductDirs,
        action: BrowserAction,
    ) -> Result<String, HostError> {
        use crate::browser_cmd::{BrowserCli, OriginArgs};
        let command = match action {
            BrowserAction::Status => BrowserCli::Status,
            BrowserAction::Doctor => BrowserCli::Doctor {
                server: None,
                node: None,
            },
            BrowserAction::Enable => BrowserCli::Enable {
                server: None,
                node: None,
                scope: Default::default(),
            },
            BrowserAction::EnableScoped { origins } => BrowserCli::Enable {
                server: None,
                node: None,
                scope: OriginArgs {
                    deny_all_origins: origins.is_empty(),
                    allowed_origins: origins,
                    ..Default::default()
                },
            },
            BrowserAction::EnablePolicyFile { path } => BrowserCli::Enable {
                server: None,
                node: None,
                scope: OriginArgs {
                    origin_policy_file: Some(path.into()),
                    ..Default::default()
                },
            },
            BrowserAction::EnableUnrestricted => BrowserCli::Enable {
                server: None,
                node: None,
                scope: OriginArgs {
                    unrestricted_origins: true,
                    ..Default::default()
                },
            },
            BrowserAction::Disable => BrowserCli::Disable,
        };
        crate::browser_cmd::execute(dirs, command)
            .await
            .map_err(|error| HostError::Failed {
                message: format!("{error:#}"),
            })
    }

    fn prepare_catalog_resume(
        &self,
        project_bucket: &str,
        id: &str,
    ) -> Result<Option<PreparedResume>, String> {
        // Interactive resume has the same busy-session semantics as
        // `atomcode-tuix`: the original runtime keeps its lease and we continue
        // from its last committed state in a native fork. The prepared lease is
        // handed straight to the runtime, so there is no acquire/drop race
        // between deciding and switching.
        let prepared =
            atomcode_daemon::legacy_convert::prepare_catalog_session_resume_or_fork_in_project(
                project_bucket,
                id,
            )
            .map_err(|error| format!("{error:#}"))?;
        Ok(prepared.map(|prepared| PreparedResume {
            session_id: prepared.view.meta.id.clone(),
            forked_from: prepared.forked_from,
            lease: prepared.lease,
        }))
    }
}

/// Install nothing and connect: the CLI supplies its services to every entry
/// point below, so a forgotten process-wide registration cannot silently turn
/// sharing off.
fn services() -> Arc<dyn HostServices> {
    Arc::new(CliServices)
}

/// Submit with the runtime's turn receipt so ACP can match its terminal.
pub(crate) async fn submit_acp_prompt(
    runtime: &atomcode_coding::CodingRuntimeHandle,
    id: String,
    input: UserInput,
) -> Result<atomcode_coding::SubmitReceipt, atomcode_coding::RuntimeError> {
    atomcode_runtime_host::submit_frontend_message(runtime, Some(&id), input, &CliServices).await
}

/// [`atomcode_runtime_host::connect`], with this binary's services.
pub fn connect(
    runtime: atomcode_coding::runtime::CodingRuntime,
    front_end: Arc<atomcode_coding::front_end::FrontEnd>,
    config: atomcode_coding::CodingAgentConfig,
    host_config: Option<Arc<dyn HostConfig>>,
) -> Result<atomcode_host_api::HostConnection, String> {
    atomcode_runtime_host::connect(runtime, front_end, config, host_config, services())
}

/// [`atomcode_runtime_host::connect_screen`], with this binary's services.
pub fn connect_screen(
    runtime: atomcode_coding::runtime::CodingRuntime,
    front_end: Arc<atomcode_coding::front_end::FrontEnd>,
    config: atomcode_coding::CodingAgentConfig,
    host_config: Option<Arc<dyn HostConfig>>,
) -> Result<atomcode_host_api::HostConnection, String> {
    atomcode_runtime_host::connect_screen(runtime, front_end, config, host_config, services())
}

/// [`atomcode_runtime_host::attach`], with this binary's services.
pub fn attach(
    runtime: atomcode_coding::runtime::CodingRuntime,
    front_end: Arc<atomcode_coding::front_end::FrontEnd>,
    config: atomcode_coding::CodingAgentConfig,
    host_config: Option<Arc<dyn HostConfig>>,
    asks_readiness: bool,
) -> Result<
    (
        atomcode_host_api::HostConnection,
        Arc<atomcode_runtime_host::RuntimeControl>,
    ),
    String,
> {
    atomcode_runtime_host::attach(
        runtime,
        front_end,
        config,
        host_config,
        asks_readiness,
        services(),
    )
}
