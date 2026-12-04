//! Library surface for the `atomcode` binary.
//!
//! Exists so integration tests (e.g. `tests/script_parity.rs`) and the binary
//! share testable modules. The bulk of the CLI still lives in `main.rs`; only
//! modules that need to be reachable from `tests/` belong here.

// Redirect ATOMCODE_HOME to a temp dir before this lib crate's tests run, so they
// don't pollute the real ~/.atomcode (mirrors the bin's ctor in main.rs).
#[cfg(test)]
#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

/// Which language this crate's tests assert in.
///
/// The same reason `atomcode-tui` says it once (`_tests_assert_in_chinese`):
/// the assertions were written against the Chinese wording and mean "in
/// Chinese, this reads …". Tests that care about *both* languages set the
/// locale themselves — `resume_hint_line` is asserted in each — and the screen
/// side is covered by `atomcode-tui/tests/language.rs`.
#[cfg(test)]
#[ctor::ctor]
fn _tests_assert_in_chinese() {
    atomcode_config::i18n::set_locale(atomcode_config::locale::Locale::ZhCn);
}

#[cfg(unix)]
pub mod askpass;
pub mod browser_cmd;
pub mod desktop;
pub mod git_auth_cmd;
pub mod grape_connect;
pub mod import_cmd;
mod mcp_setup;
pub mod project_setup;
pub mod relay;
pub mod tui_bg;
pub mod tui_changelog;
mod tui_codingplan_refresh;
pub mod tui_command_meter;
mod tui_gc;
pub mod tui_git_auth;
pub mod tui_grape;
pub mod tui_login;
pub mod tui_mcp;
pub mod tui_migration;
pub mod tui_opening;
pub mod tui_openrouter;
pub mod tui_places;
pub mod tui_plugins;
pub mod tui_providers;
pub mod tui_proxy;
pub mod tui_resume;
pub mod tui_rewind;
pub mod tui_schedule;
mod tui_schedule_ui;
pub mod tui_settings;
pub mod tui_setup;
pub mod tui_share;
pub mod tui_shell;
pub mod tui_tools;
pub mod tui_upgrade;
pub mod tui_welcome_words;
pub mod uninstall;
#[doc(hidden)]
pub mod upgrade_progress;
pub mod webui_relay;

/// ACP (Agent Client Protocol) stdio server — lets atomcode be driven by Zed /
/// multi-agent orchestrators over stdin/stdout. Wired up by the `atomcode acp`
/// subcommand in `main.rs`; the engine/dispatch/translate/permission internals
/// live here. Does not depend on `atomcode-core` (v2 stack only).
pub mod acp;

/// Host control for the coding runtime: the adapter behind `HostControl`.
/// Lives here because this binary is the host (`docs/architecture-target.md`
/// §2.4), and a Product crate must not carry a front-end contract.
pub mod host;
/// `atomcode --attach`: a screen whose runtime lives in another process — the
/// daemon's — over the host wire (`docs/plans/2026-11-28-multi-instance-memory.md`,
/// 第四片).
pub mod remote_host;

/// How many Tokio worker threads this process gets, and why.
///
/// Split out of `main.rs` so the rule can be tested without starting a
/// runtime (and without depending on how many AtomCode processes happen to be
/// running on the machine running the tests).
pub mod worker_threads;

/// The line printed after the screen is gone: how to come back to a session.
///
/// Here rather than in the binary so the exit path of the full-screen UI can
/// print one per background session in exactly the foreground's wording.
/// `bin` is the binary's own name, which only the binary knows.
pub fn resume_hint_line(bin: &str, session_id: &str, headless: bool, zh: bool) -> String {
    let cmd = if headless {
        format!("{bin} -p \"…\" --resume {session_id}")
    } else {
        format!("{bin} resume {session_id}")
    };
    use atomcode_config::i18n::{t_with, Msg};
    use atomcode_config::locale::Locale;
    let locale = if zh { Locale::ZhCn } else { Locale::En };
    t_with(locale, Msg::ResumeHint { cmd: &cmd }).into_owned()
}

/// A background session's `resume` line: the same command as
/// [`resume_hint_line`], said as the background session it is. Two lines that
/// read the same one above the other left the last one — the background one —
/// looking like the way back to the conversation that was in front.
pub fn background_resume_hint_line(bin: &str, session_id: &str, zh: bool) -> String {
    use atomcode_config::i18n::{t_with, Msg};
    use atomcode_config::locale::Locale;
    let locale = if zh { Locale::ZhCn } else { Locale::En };
    let cmd = format!("{bin} resume {session_id}");
    t_with(locale, Msg::ResumeHintBackground { cmd: &cmd }).into_owned()
}

/// The `resume` lines to print when the full-screen UI exits: the foreground
/// session's, then one per background session the exit stopped
/// (`background::Background::left_behind`), said as background ones, none
/// twice.
pub fn exit_resume_hints(
    bin: &str,
    foreground: Option<&str>,
    background: &[String],
    zh: bool,
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    foreground
        .into_iter()
        .filter(|id| !id.is_empty())
        .map(|id| (id, false))
        .chain(background.iter().map(|id| (id.as_str(), true)))
        .filter(|(id, _)| !id.is_empty() && seen.insert(id.to_string()))
        .map(|(id, behind)| {
            if behind {
                background_resume_hint_line(bin, id, zh)
            } else {
                resume_hint_line(bin, id, false, zh)
            }
        })
        .collect()
}

/// Exit text for the terminal's scrollback. A TTY may have newline
/// translation disabled, so explicitly return to column zero on every line.
/// Redirected output keeps ordinary LF and contains no terminal controls.
pub fn exit_resume_output(lines: &[String], terminal: bool) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let newline = if terminal { "\r\n" } else { "\n" };
    format!("{newline}{}{newline}", lines.join(newline))
}

/// 后台会话:一个屏幕背后的多个 runtime(`docs/plans/2026-09-25-bg-design.md`)。
pub mod background;

/// `atomcode --tui`: the full-screen UI of `atomcode-tui`, in an App of its own,
/// driving the product runtime through the handle protocol and host control.
pub mod tui_front {
    use std::sync::Arc;

    use atomcode_coding::front_end::FrontEnd;

    use crate::host::connect_screen;
    use atomcode_coding::{CodingAgentConfig, CodingRuntime};
    use atomcode_tui::launch::{self, Screen};

    /// The settings panel: the row, and the port behind it.
    ///
    /// Both, from one place, because they are one decision: the row exists
    /// because this launcher has settings to show, so a launcher that mounted the
    /// row without the port would be a panel drawing an empty list, and the port
    /// without the row is never reached. `atomcode-tui` names neither — the view
    /// is the screen's, the row is the product's.
    ///
    /// The screen, mounted and connected to `runtime` — which was started with
    /// `front_end` in its prepare options — and not yet running.
    pub async fn mount(
        runtime: CodingRuntime,
        front_end: Arc<FrontEnd>,
        config: CodingAgentConfig,
        host_config: Option<Arc<dyn crate::host::HostConfig>>,
        screen: &Screen,
        config_path: std::path::PathBuf,
        telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
        // What this launch has to say for itself, if anything
        // (`crate::tui_opening`).
        opening_notice: Option<String>,
    ) -> Result<launch::Mounted, String> {
        mount_with_background(
            runtime,
            front_end,
            config,
            host_config,
            screen,
            config_path,
            telemetry,
            opening_notice,
            None,
            None,
        )
        .await
        .map(|(mounted, _)| mounted)
    }

    /// [`mount`], with a way to start more runtimes: `/bg` keeps the session it
    /// was typed in running out of view (`crate::background`). `None` is a
    /// screen with one runtime, which refuses `/bg` rather than pretending.
    ///
    /// Hands back what holds the runtimes, so the launcher can stop the
    /// background ones when the screen is gone.
    #[allow(clippy::too_many_arguments)]
    pub async fn mount_with_background(
        runtime: CodingRuntime,
        front_end: Arc<FrontEnd>,
        config: CodingAgentConfig,
        host_config: Option<Arc<dyn crate::host::HostConfig>>,
        screen: &Screen,
        config_path: std::path::PathBuf,
        telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
        opening_notice: Option<String>,
        spawn: Option<crate::background::Spawn>,
        review_home: Option<crate::background::ReviewHome>,
    ) -> Result<(launch::Mounted, Option<Arc<crate::background::Background>>), String> {
        mount_noted(
            MountSource::Local {
                runtime,
                front_end,
                host_config,
                spawn,
                review_home,
            },
            config,
            screen,
            config_path,
            telemetry,
            opening_notice,
            None,
            None,
        )
        .await
    }

    /// [`mount`], for a screen whose runtime is in another process
    /// (`atomcode --attach`).
    ///
    /// Same rows, same ports, same screen: only the connection differs, and it
    /// is already built ([`crate::remote_host`]). `config` is this launcher's
    /// own — the rows that act on the local disk (shell, gc, resume) still need
    /// to know where this person is — while everything about the runtime is
    /// answered by the daemon over `HostControl`.
    pub async fn mount_remote(
        connection: atomcode_host_api::HostConnection,
        config: CodingAgentConfig,
        screen: &Screen,
        config_path: std::path::PathBuf,
        telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
        opening_notice: Option<String>,
        keys_note: Option<crate::tui_opening::KeysNote>,
        news: Option<crate::tui_changelog::Launch>,
    ) -> Result<launch::Mounted, String> {
        mount_noted(
            MountSource::Remote(connection),
            config,
            screen,
            config_path,
            telemetry,
            opening_notice,
            keys_note,
            news,
        )
        .await
        .map(|(mounted, _)| mounted)
    }

    /// Where the screen's runtime is: in this process, or behind a daemon.
    ///
    /// The screen cannot tell the difference — it speaks `HostControl` and reads
    /// `AgentEvent` — and that is the point of `--attach`: the same launcher, the
    /// same rows, the same ports, one connection whose three channels happen to
    /// cross a socket (`crate::remote_host`).
    ///
    /// Private to this module: `mount_remote` / `run_remote` are the way in,
    /// and a `Local` variant carries runtime pieces that are not a contract
    /// anyone else should hold.
    enum MountSource {
        Local {
            runtime: CodingRuntime,
            front_end: Arc<FrontEnd>,
            host_config: Option<Arc<dyn crate::host::HostConfig>>,
            spawn: Option<crate::background::Spawn>,
            review_home: Option<crate::background::ReviewHome>,
        },
        Remote(atomcode_host_api::HostConnection),
    }

    /// [`mount_with_background`], with the first-launch keys line for the foot
    /// of the welcome (`crate::tui_opening::keys_note`). Only a person's launch
    /// passes one: `mount` is every test's way in, and a test must not see it.
    #[allow(clippy::too_many_arguments)]
    async fn mount_noted(
        source: MountSource,
        config: CodingAgentConfig,
        screen: &Screen,
        config_path: std::path::PathBuf,
        telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
        opening_notice: Option<String>,
        keys_note: Option<crate::tui_opening::KeysNote>,
        news: Option<crate::tui_changelog::Launch>,
    ) -> Result<(launch::Mounted, Option<Arc<crate::background::Background>>), String> {
        // Both additions belong: the host configuration is what makes
        // `HostCommand::Settings`/`SwitchModel` answerable, and the settings row
        // is the panel `/config` pulls up. They are not alternatives — one is
        // what a host can be asked, the other is what this screen can show.
        // The welcome-words row is the same shape as the settings one: the
        // screen owns the opening block, this launcher owns the sentences in it
        // (they live in `atomcode-config`, which the screen must not depend on),
        // and the row is how the second reaches the first.
        // Taken before the config is moved into `connect`: the plugins port
        // resolves project-scoped installs against it, and it is the one thing
        // here that is about *where this session is* rather than about the
        // configuration file.
        // A resumed conversation keeps its command input so the user can
        // recover with /login or /provider without losing access to history.
        // A remote screen's provider is the daemon's business: the answer comes
        // back through `HostCommand::Readiness`, so there is nothing to ask here.
        let (reason, resumed) = match &source {
            MountSource::Local { runtime, .. } => (
                runtime.handle.provider_unavailable_reason(),
                runtime
                    .session
                    .as_ref()
                    .is_some_and(|session| session.resumed),
            ),
            MountSource::Remote(_) => (None, false),
        };
        let needs_model_setup = !resumed
            && matches!(
                reason,
                Some(atomcode_coding::ProviderUnavailableReason::NotConfigured)
                    | Some(atomcode_coding::ProviderUnavailableReason::AuthenticationRequired)
            );
        let model_setup = Arc::new(atomcode_tui::model_setup::ModelSetup::new(
            needs_model_setup,
            matches!(
                reason,
                Some(atomcode_coding::ProviderUnavailableReason::AuthenticationRequired)
            ),
        ));
        let working_dir = config.working_dir.clone();
        let dirs = config.dirs.clone();
        let (connection, background) = match source {
            MountSource::Local {
                runtime,
                front_end,
                host_config,
                spawn: Some(spawn),
                review_home,
            } => {
                let (connection, background) =
                    crate::background::connect(runtime, front_end, config, host_config, spawn)?;
                // From here on the model's `code_review` in the conversation in
                // front runs where `/review` does.
                if let Some(home) = &review_home {
                    home.bind(&background);
                }
                (connection, Some(background))
            }
            MountSource::Local {
                runtime,
                front_end,
                host_config,
                spawn: None,
                ..
            } => (
                connect_screen(runtime, front_end, config, host_config)?,
                None,
            ),
            // Already connected: the daemon owns the runtime, so there is no
            // background to start here either.
            MountSource::Remote(connection) => (connection, None),
        };
        let mut layers = vec![
            crate::tui_settings::row_layer(),
            crate::tui_providers::row_layer(),
            crate::tui_plugins::row_layer(),
            crate::tui_tools::row_layer(),
            crate::tui_mcp::row_layer(),
            crate::tui_rewind::row_layer(),
            crate::tui_resume::row_layer(),
            crate::tui_bg::row_layer(),
            crate::tui_login::row_layer(),
            crate::tui_codingplan_refresh::row_layer(),
            crate::tui_git_auth::row_layer(),
            // Grape consent is not deployed on the public cloud yet. Keep its
            // TUI command unmounted until the service is ready.
            crate::tui_welcome_words::row_layer(),
            crate::tui_opening::row_layer(),
            crate::tui_shell::row_layer(),
            crate::tui_upgrade::row_layer(),
            crate::tui_gc::row_layer(),
            crate::tui_changelog::row_layer(),
            crate::tui_proxy::row_layer(),
            crate::tui_schedule::row_layer(),
            crate::tui_openrouter::row_layer(),
            crate::tui_places::row_layer(),
            crate::tui_share::row_layer(),
        ];
        let hint_root = working_dir.clone();
        let hint_dirs = dirs.clone();
        let sessions_root =
            atomcode_capabilities::session::SessionManager::sessions_root(dirs.user());
        let notice_root = sessions_root.clone();
        let (capabilities, low_space) = tokio::task::spawn_blocking(move || {
            (
                crate::project_setup::startup_hint(&hint_root, &hint_dirs),
                crate::tui_gc::low_space_notice(&notice_root),
            )
        })
        .await
        .unwrap_or_default();
        let opening_notice = match (opening_notice, low_space) {
            (Some(notice), Some(low_space)) => Some(format!("{notice}\n{low_space}")),
            (notice, low_space) => notice.or(low_space),
        };
        let mut rows: Vec<Arc<dyn atomcode_plexus::Plugin>> = vec![
            Arc::new(crate::tui_settings::SettingsRow),
            Arc::new(crate::tui_providers::ProvidersRow),
            Arc::new(crate::tui_plugins::PluginsRow {
                config_path: config_path.clone(),
            }),
            Arc::new(crate::tui_tools::ToolsRow),
            Arc::new(crate::tui_mcp::McpRow),
            Arc::new(crate::tui_rewind::RewindRow),
            Arc::new(crate::tui_resume::ResumeRow),
            Arc::new(crate::tui_bg::BgRow),
            Arc::new(crate::tui_login::LoginRow {
                model_setup,
                config_path: config_path.clone(),
                telemetry: telemetry.clone(),
            }),
            Arc::new(crate::tui_codingplan_refresh::CodingPlanRefreshRow {
                config_path: config_path.clone(),
            }),
            Arc::new(crate::tui_git_auth::GitAuthRow {
                user_dir: atomcode_coding::config::product_dirs_from_env()
                    .user()
                    .to_path_buf(),
            }),
            Arc::new(crate::tui_welcome_words::WelcomeWordsRow),
            Arc::new(crate::tui_opening::OpeningRow {
                notice: opening_notice,
                keys: keys_note,
                news,
                capabilities,
            }),
            Arc::new(crate::tui_upgrade::UpgradeRow),
            Arc::new(crate::tui_gc::GcRow { sessions_root }),
            Arc::new(crate::tui_changelog::ChangelogRow {
                seen: atomcode_config::changelog::seen_path(
                    &atomcode_config::config::Config::config_dir(),
                ),
            }),
            Arc::new(crate::tui_shell::ShellRow {
                working_dir: working_dir.clone(),
            }),
            Arc::new(crate::tui_proxy::ProxyRow {
                config_path: config_path.clone(),
            }),
            Arc::new(crate::tui_schedule::ScheduleRow),
            Arc::new(crate::tui_openrouter::OpenRouterRow {
                config_path: config_path.clone(),
            }),
            Arc::new(crate::tui_places::PlacesRow {
                config_path: config_path.clone(),
            }),
            Arc::new(crate::tui_share::ShareRow {
                config_path: config_path.clone(),
            }),
        ];
        // The eighth row, and only when there is something to count into:
        // a launch with telemetry off has no such row at all, which is what
        // `--dump-config` should show rather than a row that does nothing.
        if let Some(telemetry) = telemetry {
            layers.push(crate::tui_command_meter::row_layer());
            rows.push(Arc::new(crate::tui_command_meter::CommandMeterRow {
                telemetry,
            }));
        }
        let layer_refs: Vec<&str> = layers.iter().map(String::as_str).collect();
        launch::mount_with(
            screen,
            &layer_refs,
            &rows,
            launch::Ports {
                settings: Some(crate::tui_settings::ConfigSettings::new(
                    config_path.clone(),
                )),
                providers: Some(crate::tui_providers::ConfigProviders::new(
                    config_path.clone(),
                )),
                plugins: Some(crate::tui_plugins::DiskPlugins::new(working_dir.clone())),
                migration: Some(Arc::new(crate::tui_migration::DiskMigration::new(
                    dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from(".")),
                    dirs.clone(),
                    config_path.clone(),
                ))),
                setup: Some(crate::tui_setup::DiskSetup::new(
                    working_dir,
                    dirs.clone(),
                    config_path,
                )),
                dirs: Some(dirs),
            },
            connection,
        )
        .await
        .map(|mounted| (mounted, background))
    }

    /// What host control resolves configuration with for `atomcode --tui`: the
    /// config file as it is when asked — so signing in again reads credentials
    /// written since start — and a model resolved the way startup resolves
    /// `--provider` (`docs/adr/0021`, M5.4 addendum).
    pub struct ConfigFile {
        pub path: std::path::PathBuf,
        pub working_dir: std::path::PathBuf,
        pub telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
        pub skip_permissions: bool,
        /// A launch-time `--provider`, which signing in again keeps.
        pub provider_override: Option<String>,
    }

    impl ConfigFile {
        fn persist_reasoning(
            &self,
            selection: &str,
            key: &str,
            value: toml_edit::Item,
        ) -> Result<Option<crate::host::ConfigFingerprintChange>, String> {
            atomcode_config::store::ConfigStore::new(&self.path)
                .update_document_with_base_revision(|document, snapshot| {
                    let section = if document
                        .get("models")
                        .and_then(|models| models.get(selection))
                        .is_some_and(|entry| entry.as_table_like().is_some())
                    {
                        "models"
                    } else if document
                        .get("providers")
                        .and_then(|providers| providers.get(selection))
                        .is_some_and(|entry| entry.as_table_like().is_some())
                    {
                        "providers"
                    } else {
                        anyhow::bail!("no persistent configuration entry for model `{selection}`");
                    };
                    if key == "reasoning_effort" {
                        let effort = value.as_str().expect("effort is stored as a string");
                        let provider = snapshot
                            .and_then(|snapshot| snapshot.config.provider_config_for_selection(selection))
                            .ok_or_else(|| anyhow::anyhow!("cannot resolve persistent model `{selection}`"))?;
                        // Resetting an unconfigured endpoint must not create a capability flag.
                        if effort == "auto" && provider.reasoning_effort.is_none() {
                            return Ok(());
                        }
                        if atomcode_config::config::clamp_effort_to_levels(
                            Some(effort), provider.reasoning_effort_levels.as_deref(),
                        ).is_none() {
                            anyhow::bail!("reasoning effort `{effort}` is no longer allowed for model `{selection}`");
                        }
                    }
                    document[section][selection][key] = value;
                    Ok(())
                })
                .map(|(base, commit)| base.map(|base| crate::host::ConfigFingerprintChange {
                    before: self.fingerprint_for(Some(base)),
                    after: self.fingerprint_for(Some(commit.snapshot.revision)),
                }))
                .map_err(|error| format!("{error:#}"))
        }

        fn fingerprint_for(
            &self,
            revision: Option<atomcode_config::store::ConfigRevision>,
        ) -> String {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            revision.hash(&mut hasher);
            self.provider_override.hash(&mut hasher);
            self.skip_permissions.hash(&mut hasher);
            format!("{:x}", hasher.finish())
        }

        fn resolve(&self, model: Option<&str>) -> Result<CodingAgentConfig, String> {
            use atomcode_config::config::Config;
            let config = if self.path.exists() {
                Config::load(&self.path).map_err(|e| e.to_string())?
            } else {
                Config::default()
            };
            if let Some(model) = model {
                config
                    .resolve_model(Some(model))
                    .map_err(|_| format!("no model `{model}` is configured"))?;
            }
            let runtime = atomcode_coding::CodingRuntimeConfig::from_config(
                &config,
                &self.working_dir,
                atomcode_coding::config::product_dirs_from_env(),
                model,
                self.telemetry.clone(),
                self.skip_permissions,
                true,
            );
            // As the interactive runtime's is built at start.
            let mut agent = crate::automation_agent_config(&runtime);
            agent.round_cap_checkpoint = true;
            agent.background_wakeups = true;
            Ok(agent)
        }
    }

    impl crate::host::HostConfig for ConfigFile {
        fn for_model(&self, model: &str) -> Result<CodingAgentConfig, String> {
            self.resolve(Some(model))
        }
        fn current(&self) -> Result<CodingAgentConfig, String> {
            self.resolve(self.provider_override.as_deref())
        }

        fn after_sign_in(&self) -> Result<CodingAgentConfig, String> {
            self.resolve(None)
        }

        /// The settings catalog, with what the file says each is set to.
        ///
        /// The same catalog `/config` in the settings UI reads and the one the
        /// agent is told about, so three readers cannot disagree about what is
        /// editable.
        fn settings(&self) -> Vec<atomcode_host_api::Setting> {
            use atomcode_config::config::Config;
            use atomcode_config::i18n::{t as pt, Msg as PMsg};
            use atomcode_config::settings::{ApplyPolicy, SettingKind, SETTINGS};
            let config = if self.path.exists() {
                Config::load(&self.path).unwrap_or_default()
            } else {
                Config::default()
            };
            SETTINGS
                .iter()
                .map(|spec| atomcode_host_api::Setting {
                    id: spec.id.to_string(),
                    label: spec.label().to_string(),
                    value: spec.value(&config),
                    accepts: match spec.kind {
                        SettingKind::Boolean => "true | false".into(),
                        SettingKind::OptionalBoolean => {
                            pt(PMsg::SettingAcceptsOptionalBool).into_owned()
                        }
                        SettingKind::Integer { min, max } => format!("{min}–{max}"),
                        SettingKind::Choice(values) => values.join(" | "),
                        SettingKind::Text => String::new(),
                    },
                    applies: match spec.apply {
                        ApplyPolicy::ImmediateUi => pt(PMsg::AppliesNow).into_owned(),
                        ApplyPolicy::NextTurn => pt(PMsg::AppliesNextTurnCli).into_owned(),
                        ApplyPolicy::AgentReassemble => {
                            pt(PMsg::AppliesAgentReassemble).into_owned()
                        }
                        ApplyPolicy::CapabilityReprepare => {
                            pt(PMsg::AppliesCapabilityReprepare).into_owned()
                        }
                        ApplyPolicy::NextStartup => pt(PMsg::AppliesNextStartup).into_owned(),
                    },
                })
                .collect()
        }

        /// Write one into the file, in place.
        ///
        /// `toml_edit` rather than serialize-the-whole-config: a person's file
        /// has their comments and their ordering in it, and rewriting it whole
        /// would quietly throw both away.
        fn set_setting(&self, id: &str, value: &str) -> Result<(), String> {
            use atomcode_config::i18n::{t as pt, Msg as PMsg};
            use atomcode_config::settings::SETTINGS;
            let spec = SETTINGS
                .iter()
                .find(|spec| spec.id == id)
                .ok_or_else(|| pt(PMsg::NoSuchSettingCli { id }).into_owned())?;
            let text = std::fs::read_to_string(&self.path).unwrap_or_default();
            let mut document: toml_edit::DocumentMut =
                text.parse().map_err(|e: toml_edit::TomlError| {
                    pt(PMsg::ConfigFileUnreadable {
                        error: &e.to_string(),
                    })
                    .into_owned()
                })?;
            spec.patch(&mut document, value).map_err(|e| {
                pt(PMsg::SettingValueRejected {
                    value,
                    error: &e.to_string(),
                })
                .into_owned()
            })?;
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            std::fs::write(&self.path, document.to_string()).map_err(|e| e.to_string())
        }

        /// Take the key out, so the setting follows this build again.
        ///
        /// A file that is not there is already in that state, which is why a
        /// missing file is not an error: what was asked for is the outcome, and
        /// the outcome holds.
        fn reset_setting(&self, id: &str) -> Result<(), String> {
            use atomcode_config::i18n::{t as pt, Msg as PMsg};
            use atomcode_config::settings::SETTINGS;
            let spec = SETTINGS
                .iter()
                .find(|spec| spec.id == id)
                .ok_or_else(|| pt(PMsg::NoSuchSettingCli { id }).into_owned())?;
            let Ok(text) = std::fs::read_to_string(&self.path) else {
                return Ok(());
            };
            let mut document: toml_edit::DocumentMut =
                text.parse().map_err(|e: toml_edit::TomlError| {
                    pt(PMsg::ConfigFileUnreadable {
                        error: &e.to_string(),
                    })
                    .into_owned()
                })?;
            spec.reset(&mut document);
            std::fs::write(&self.path, document.to_string()).map_err(|e| e.to_string())
        }

        fn set_reasoning_effort(
            &self,
            selection: &str,
            effort: Option<atomcode_kernel::provider::ReasoningEffort>,
        ) -> Result<Option<crate::host::ConfigFingerprintChange>, String> {
            self.persist_reasoning(
                selection,
                "reasoning_effort",
                toml_edit::value(effort.map(|effort| effort.as_str()).unwrap_or("auto")),
            )
        }

        fn set_thinking_enabled(
            &self,
            selection: &str,
            on: bool,
        ) -> Result<Option<crate::host::ConfigFingerprintChange>, String> {
            self.persist_reasoning(selection, "thinking_enabled", toml_edit::value(on))
        }

        /// Persist `model` as `default_model`, in place, so a `/model` switch
        /// survives the next start.
        ///
        /// `toml_edit` rather than a whole rewrite, for the same reason
        /// [`Self::set_setting`] does it: the file keeps its comments and order.
        /// A selection that does not resolve against the file on disk — an
        /// ephemeral OAuth/login model that lives only in the running config —
        /// is left unwritten, so the file never points `default_model` at
        /// something a fresh start cannot find (it would just fall back).
        fn set_default_model(&self, model: &str) -> Result<(), String> {
            use atomcode_config::config::Config;
            let disk = if self.path.exists() {
                Config::load(&self.path).map_err(|e| e.to_string())?
            } else {
                // No file yet: nothing persistent to point at, and writing a
                // bare `default_model` with no providers would not resolve.
                return Ok(());
            };
            if disk.resolve_model(Some(model)).is_err() {
                // Runtime-only selection — keep the switch live-only.
                return Ok(());
            }
            // Propagate a read error rather than `unwrap_or_default()`: the file
            // was readable a line ago (the load above), so a failure here is a
            // real one, and defaulting to "" would parse an empty document and
            // write it back — wiping every provider, model and setting to leave
            // a bare `default_model`.
            let text = std::fs::read_to_string(&self.path).map_err(|e| e.to_string())?;
            let mut document: toml_edit::DocumentMut =
                text.parse().map_err(|e: toml_edit::TomlError| {
                    atomcode_config::i18n::t(atomcode_config::i18n::Msg::ConfigFileUnreadable {
                        error: &e.to_string(),
                    })
                    .into_owned()
                })?;
            atomcode_config::provider_edit::set_default_model(&mut document, Some(model));
            std::fs::write(&self.path, document.to_string()).map_err(|e| e.to_string())
        }

        /// The configured providers, as choices — id, kind, model.
        ///
        /// **The key is not read.** A `ProviderConfig` carries an `api_key`, and
        /// this answer is printed on a screen and kept in a log; the only defence
        /// that holds is that the credential never enters the value, which is
        /// why `about` is built field by field rather than from the struct.
        fn providers(&self) -> Vec<atomcode_host_api::ProviderChoice> {
            use atomcode_config::config::Config;
            let Ok(config) = Config::load(&self.path) else {
                return Vec::new();
            };
            let mut out: Vec<atomcode_host_api::ProviderChoice> = config
                .providers
                .iter()
                .map(|(id, p)| atomcode_host_api::ProviderChoice {
                    id: id.clone(),
                    about: format!("{} · {}", p.provider_type, p.model),
                })
                .collect();
            // By name, so the list is the same list every time it is opened —
            // a `HashMap`'s order is not.
            out.sort_by(|a, b| a.id.cmp(&b.id));
            out
        }

        /// Who is signed in, from the stored credentials.
        ///
        /// The name and the email, never the token — this answer is printed on
        /// a screen and kept in a log.
        /// 两个开关按现在的文件读,不是启动时抓一份。
        ///
        /// 它们的应用时机是 `NextTurn`(`config/settings.rs`),而“下一回合”正是
        /// 发通知的那一刻 —— 拨了开关就该下一次生效,而不是重启之后。
        fn notifications(&self) -> atomcode_config::config::NotificationConfig {
            atomcode_config::config::Config::load(&self.path)
                .map(|config| config.notifications)
                .unwrap_or_default()
        }

        /// 同一个账号下的好几个选择折成一个名字。
        fn accounts(&self) -> std::collections::HashMap<String, String> {
            atomcode_config::config::Config::load(&self.path)
                .map(|config| {
                    config
                        .logical_models()
                        .into_iter()
                        .map(|(id, model)| (id, model.account))
                        .collect()
                })
                .unwrap_or_default()
        }

        fn identity(&self) -> Option<crate::host::Identity> {
            let auth = atomcode_auth::get_stored_auth(
                atomcode_coding::config::product_dirs_from_env().user(),
            )?;
            Some(crate::host::Identity {
                who: auth.user.name.unwrap_or(auth.user.username),
                detail: auth.user.email,
                // Which file to delete when the answer above is the wrong
                // account, and which one was copied to the other machine.
                stored_at: Some(
                    atomcode_auth::auth_file_path(
                        atomcode_coding::config::product_dirs_from_env().user(),
                    )
                    .display()
                    .to_string(),
                ),
            })
        }

        /// The file's bytes, hashed. A file that has not been edited reads the
        /// same, and a reload then leaves the running graph where it is.
        ///
        /// The contents rather than the modification time: a config written by
        /// a tool that rewrites the whole file on every save (which is what an
        /// editor does) would otherwise look changed every time it was opened.
        /// No file is its own answer — `default` is a configuration too, and it
        /// is the same one until a file appears.
        fn fingerprint(&self) -> Option<String> {
            // What a model id resolves to also depends on what was asked for at
            // launch, which is not in the file.
            let revision = match std::fs::read(&self.path) {
                Ok(bytes) => Some(atomcode_config::store::ConfigRevision::from_bytes(&bytes)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return None,
            };
            Some(self.fingerprint_for(revision))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::host::HostConfig;

        const CONFIG: &str = r#"
default_model = "custom/a"

[provider_accounts.custom]
provider = "openai-compatible"
base_url = "https://example.invalid/v1"
api_key = "k"

[models."custom/a"]
account = "custom"
model = "vendor-a"

[models."custom/b"]
account = "custom"
model = "vendor-b"
"#;

        #[test]
        fn resetting_an_unconfigured_effort_does_not_declare_capability() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, CONFIG).unwrap();
            let file = ConfigFile {
                path: path.clone(),
                working_dir: dir.path().into(),
                telemetry: None,
                skip_permissions: false,
                provider_override: None,
            };
            file.set_reasoning_effort("custom/a", None).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), CONFIG);
            assert!(
                !file
                    .for_model("custom/a")
                    .unwrap()
                    .supports_reasoning_effort
            );
        }

        /// The settings a person may change are read from the file and written
        /// back into it — keeping their comments and their ordering
        /// (`docs/plans/2026-09-18-tui-panels-and-commands-inventory.md` A3).
        ///
        /// Rewriting the file from a serialized config would pass this if it
        /// only checked the value; the comment is what proves it was edited in
        /// place, which is what a person's config file deserves.
        #[test]
        fn reasoning_preferences_survive_fresh_loads_for_models_and_legacy_providers() {
            use atomcode_kernel::provider::ReasoningEffort;
            for (selection, source) in [
                ("p", "default_provider = \"p\"\n[providers.p]\ntype = \"openai\"\nmodel = \"custom\"\nbase_url = \"http://localhost/v1\"\nreasoning_effort_levels = [\"low\", \"high\"]\n[providers.other]\ntype = \"openai\"\nmodel = \"other\"\nreasoning_effort = \"low\"\n"),
                ("custom/a", CONFIG),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("config.toml");
                std::fs::write(&path, format!("# keep this comment\n{source}")).unwrap();
                let file = ConfigFile { path: path.clone(), working_dir: dir.path().into(), telemetry: None, skip_permissions: false, provider_override: None };
                file.set_reasoning_effort(selection, Some(ReasoningEffort::High)).unwrap();
                atomcode_config::store::ConfigStore::new(&path).update_document(|document| {
                    document["ui"]["theme"] = toml_edit::value("light");
                    Ok(())
                }).unwrap();
                let before = file.fingerprint().unwrap();
                let change = file.set_thinking_enabled(selection, true).unwrap().unwrap();
                assert_eq!(change.before, before);
                assert_eq!(Some(change.after), file.fingerprint());
                let fresh = file.for_model(selection).unwrap();
                assert_eq!(fresh.chat_options.reasoning_effort, Some(ReasoningEffort::High));
                assert_eq!(fresh.thinking_enabled, Some(true));
                assert!(std::fs::read_to_string(&path).unwrap().contains("# keep this comment"));
                file.set_reasoning_effort(selection, None).unwrap();
                file.set_thinking_enabled(selection, false).unwrap();
                let fresh = file.for_model(selection).unwrap();
                assert_eq!(fresh.chat_options.reasoning_effort, None);
                assert_eq!(fresh.thinking_enabled, Some(false));
                assert_eq!(fresh.supports_reasoning_effort, selection == "p", "only the declared level catalog keeps the capability after resetting");
                let before = std::fs::read_to_string(&path).unwrap();
                assert!(before.contains("theme = \"light\""), "concurrent edits must survive");
                assert!(before.contains("reasoning_effort = \"auto\""));
                assert!(file.set_thinking_enabled("runtime-only/missing", true).is_err());
                assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
                if selection == "p" {
                    assert!(before.contains("reasoning_effort = \"low\""), "other provider is unchanged");
                }
            }
        }

        #[test]
        fn effort_save_checks_the_latest_disk_levels() {
            use atomcode_kernel::provider::ReasoningEffort;
            for (selection, source, section) in [
                ("p", "default_provider = \"p\"\n[providers.p]\ntype = \"openai\"\nmodel = \"custom\"\nbase_url = \"http://localhost/v1\"\n", "providers"),
                ("custom/a", CONFIG, "models"),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("config.toml");
                std::fs::write(&path, source).unwrap();
                let file = ConfigFile { path: path.clone(), working_dir: dir.path().into(), telemetry: None, skip_permissions: false, provider_override: None };
                file.set_reasoning_effort(selection, Some(ReasoningEffort::High)).unwrap();
                atomcode_config::store::ConfigStore::new(&path).update_document(|document| {
                    let mut levels = toml_edit::Array::new();
                    levels.push("low");
                    document[section][selection]["reasoning_effort_levels"] = toml_edit::value(levels);
                    Ok(())
                }).unwrap();
                let before = std::fs::read_to_string(&path).unwrap();
                let error = file.set_reasoning_effort(selection, Some(ReasoningEffort::High)).unwrap_err();
                assert!(error.contains("no longer allowed"), "{error}");
                assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
                file.set_reasoning_effort(selection, Some(ReasoningEffort::Low)).unwrap();
                assert_eq!(file.for_model(selection).unwrap().chat_options.reasoning_effort, Some(ReasoningEffort::Low));
                file.set_reasoning_effort(selection, None).unwrap();
                assert_eq!(file.for_model(selection).unwrap().chat_options.reasoning_effort, None);
            }
        }

        #[test]
        fn a_setting_is_read_from_the_file_and_written_back_into_it() {
            use crate::host::HostConfig;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, "# 我自己写的注释\n[ui]\ntheme = \"dark\"\n").unwrap();
            let file = ConfigFile {
                path: path.clone(),
                working_dir: dir.path().to_path_buf(),
                telemetry: None,
                skip_permissions: false,
                provider_override: None,
            };

            let listed = file.settings();
            let theme = listed
                .iter()
                .find(|s| s.id == "ui.theme")
                .expect("the theme is a setting a person may change");
            assert_eq!(theme.value, "dark", "read from the file as it is");
            assert!(
                theme.accepts.contains("light"),
                "and says what it accepts: {theme:?}"
            );
            assert!(!theme.applies.is_empty(), "and when it takes effect");

            file.set_setting("ui.theme", "light").unwrap();
            let after = std::fs::read_to_string(&path).unwrap();
            assert!(after.contains("\"light\""), "written: {after}");
            assert!(
                after.contains("# 我自己写的注释"),
                "the person's own file survived the edit: {after}"
            );
            assert_eq!(
                file.settings()
                    .iter()
                    .find(|s| s.id == "ui.theme")
                    .map(|s| s.value.clone()),
                Some("light".into()),
                "and reading it again says the new value"
            );

            // A value the setting does not accept, and an id nobody offers, are
            // both refused rather than written.
            assert!(file.set_setting("ui.theme", "chartreuse").is_err());
            assert!(file.set_setting("no.such.setting", "1").is_err());
            assert!(std::fs::read_to_string(&path)
                .unwrap()
                .contains("\"light\""));

            // Restoring the default **takes the key out**, rather than writing
            // today's default into it. The difference does not show the day it
            // is done and shows every day after: a key that is gone follows
            // this build, and one holding the value the default happens to have
            // now has stopped following it.
            file.reset_setting("ui.theme").unwrap();
            let unset = std::fs::read_to_string(&path).unwrap();
            assert!(
                !unset.contains("theme"),
                "the key is gone, not rewritten: {unset}"
            );
            assert!(
                unset.contains("# 我自己写的注释"),
                "and the person's own file survived that too: {unset}"
            );
            assert!(file.reset_setting("no.such.setting").is_err());
        }

        /// A `/model <id>` switch is persisted, in place, so the next start opens
        /// on it instead of the old default — the fix for "the switch reverts on
        /// restart". A selection that does not resolve against the file (an
        /// ephemeral/runtime-only model) is left unwritten so the file never
        /// points at something a fresh start cannot find.
        #[test]
        fn switching_the_model_persists_the_resolvable_one_and_skips_the_rest() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, format!("# 我的注释\n{CONFIG}")).unwrap();
            let file = ConfigFile {
                path: path.clone(),
                working_dir: dir.path().to_path_buf(),
                telemetry: None,
                skip_permissions: false,
                provider_override: None,
            };

            // A configured model is written as the new default, in place.
            file.set_default_model("custom/b").unwrap();
            let after = std::fs::read_to_string(&path).unwrap();
            assert!(
                after.contains(r#"default_model = "custom/b""#),
                "the selection was persisted: {after}"
            );
            assert!(
                after.contains("# 我的注释"),
                "the person's file survived the edit: {after}"
            );
            assert_eq!(
                atomcode_config::config::Config::load(&path)
                    .unwrap()
                    .default_model
                    .as_deref(),
                Some("custom/b"),
                "and a fresh load resolves the switched-to model"
            );

            // An id the file cannot resolve is not written — the old default holds.
            file.set_default_model("oauth-only/runtime").unwrap();
            let unchanged = std::fs::read_to_string(&path).unwrap();
            assert!(
                unchanged.contains(r#"default_model = "custom/b""#),
                "a runtime-only selection is not persisted: {unchanged}"
            );
        }

        /// What a reload compares: the same file reads the same, an edited one
        /// reads differently, and so does a launch flag that changes what a
        /// model id resolves to (`docs/adr/0022` §2).
        ///
        /// This is what keeps a reload from rebuilding the running graph when
        /// nothing about the configuration moved — and from *not* rebuilding it
        /// when something did.
        #[test]
        fn the_configuration_reads_the_same_until_it_is_edited() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let file = |provider_override: Option<&str>| ConfigFile {
                path: path.clone(),
                working_dir: dir.path().to_path_buf(),
                telemetry: None,
                skip_permissions: false,
                provider_override: provider_override.map(str::to_string),
            };
            // No file yet: still an answer, and a stable one.
            let none = file(None).fingerprint();
            assert!(none.is_some());
            assert_eq!(none, file(None).fingerprint());

            std::fs::write(&path, CONFIG).unwrap();
            let written = file(None).fingerprint();
            assert_ne!(written, none, "a file appearing is a configuration change");
            assert_eq!(
                written,
                file(None).fingerprint(),
                "reading it twice is not a change"
            );

            std::fs::write(
                &path,
                CONFIG.replace(
                    "default_model = \"custom/a\"",
                    "default_model = \"custom/b\"",
                ),
            )
            .unwrap();
            assert_ne!(file(None).fingerprint(), written, "an edit is a change");

            // Not everything a model id resolves through is in the file.
            assert_ne!(
                file(Some("custom/b")).fingerprint(),
                file(None).fingerprint(),
                "what was asked for at launch counts too"
            );
        }

        /// A model is resolved from the config file by the id a person picks it
        /// by; one it does not configure is refused; and what signing in reads
        /// is the file as it is now, not as it was at start.
        #[test]
        fn models_and_signing_in_are_resolved_from_the_config_file_as_it_is_now() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, CONFIG).unwrap();
            let file = ConfigFile {
                path: path.clone(),
                working_dir: dir.path().to_path_buf(),
                telemetry: None,
                skip_permissions: false,
                provider_override: None,
            };
            assert_eq!(file.for_model("custom/b").unwrap().model, "vendor-b");
            assert!(file.for_model("custom/nope").is_err());
            assert_eq!(file.current().unwrap().model, "vendor-a");

            std::fs::write(
                &path,
                CONFIG.replace(
                    "default_model = \"custom/a\"",
                    "default_model = \"custom/b\"",
                ),
            )
            .unwrap();
            assert_eq!(file.current().unwrap().model, "vendor-b");

            let pinned = ConfigFile {
                provider_override: Some("custom/a".into()),
                ..file
            };
            assert_eq!(pinned.current().unwrap().model, "vendor-a");
            assert_eq!(pinned.after_sign_in().unwrap().model, "vendor-b");
        }
    }

    /// Run the screen until the person leaves.
    pub async fn run(
        runtime: CodingRuntime,
        front_end: Arc<FrontEnd>,
        config: CodingAgentConfig,
        host_config: Option<Arc<dyn crate::host::HostConfig>>,
        screen: &Screen,
        config_path: std::path::PathBuf,
        telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
        opening_notice: Option<String>,
        // The release's one line, when this launch has one to tell
        // (`crate::tui_changelog::Launch`); drawn at the welcome's foot.
        news: Option<crate::tui_changelog::Launch>,
        spawn: Option<crate::background::Spawn>,
        review_home: Option<crate::background::ReviewHome>,
        process_start: std::time::Instant,
    ) -> Result<Option<Left>, String> {
        let ui_start = std::time::Instant::now();
        // Here and not in `mount`: this is a person's launch, and `mount` is
        // also every test's — a test must not spend the one-time notice, nor
        // write its marker.
        let keys_marker =
            crate::tui_opening::keys_notice_marker(&atomcode_config::config::Config::config_dir());
        let keys_note = crate::tui_opening::keys_note(&keys_marker);
        // Started again by an upgrade: say so once, among this launch's notices,
        // and take the variable out of the environment at once — every process
        // this one starts (a `!` command, a tool's shell) would inherit it, and
        // another atomcode among them would claim an upgrade it never had.
        let opening_notice = crate::tui_opening::with_upgrade_notice(
            opening_notice,
            std::env::var(crate::tui_opening::UPGRADED_FROM_ENV).ok(),
        );
        std::env::remove_var(crate::tui_opening::UPGRADED_FROM_ENV);
        let (mounted, background) = mount_noted(
            MountSource::Local {
                runtime,
                front_end,
                host_config,
                spawn,
                review_home,
            },
            config,
            screen,
            config_path,
            telemetry,
            opening_notice,
            keys_note,
            news,
        )
        .await?;
        let ctx = mounted.app.context();
        if let Some(surface) = ctx.service::<atomcode_tui::plugin::SurfaceSvc>() {
            surface.time_first_frame(process_start, ui_start);
        }
        let result = mounted.ui.run(&ctx, None).await;
        // 屏幕没了,后台的会话也停下:取消跑着的回合(半截回复落进日志),放掉租约
        // (`docs/plans/2026-09-25-bg-design.md` §五)。
        //
        // 回来的是被停掉的后台会话,启动器照前台那句的格式给每个打一行 resume 提示。
        let left = match background {
            Some(background) => {
                background.shutdown_all().await;
                Some(Left {
                    foreground: background.front_at_exit(),
                    background: background.left_behind(),
                })
            }
            None => None,
        };
        result.map(|()| left)
    }

    /// [`run`], for a screen attached to a daemon (`--attach`).
    ///
    /// Same launch, same rows, same screen. What is missing is this process's own
    /// runtime: there is none to hand over, and none to stop on the way out — the
    /// session belongs to the daemon.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_remote(
        connection: atomcode_host_api::HostConnection,
        config: CodingAgentConfig,
        screen: &Screen,
        config_path: std::path::PathBuf,
        telemetry: Option<Arc<atomcode_telemetry::Telemetry>>,
        opening_notice: Option<String>,
        news: Option<crate::tui_changelog::Launch>,
        process_start: std::time::Instant,
    ) -> Result<Option<Left>, String> {
        let ui_start = std::time::Instant::now();
        let keys_marker =
            crate::tui_opening::keys_notice_marker(&atomcode_config::config::Config::config_dir());
        let keys_note = crate::tui_opening::keys_note(&keys_marker);
        let opening_notice = crate::tui_opening::with_upgrade_notice(
            opening_notice,
            std::env::var(crate::tui_opening::UPGRADED_FROM_ENV).ok(),
        );
        std::env::remove_var(crate::tui_opening::UPGRADED_FROM_ENV);
        let mounted = mount_remote(
            connection,
            config,
            screen,
            config_path,
            telemetry,
            opening_notice,
            keys_note,
            news,
        )
        .await?;
        let ctx = mounted.app.context();
        if let Some(surface) = ctx.service::<atomcode_tui::plugin::SurfaceSvc>() {
            surface.time_first_frame(process_start, ui_start);
        }
        let result = mounted.ui.run(&ctx, None).await;
        // Nothing to stop: no runtime of this process's, so no background either.
        result.map(|()| None)
    }

    /// What the screen left behind that a person can come back to: the
    /// session in front as it went (not the one it started on — `/bg`,
    /// `/resume` and `/session` move it), and the background sessions it
    /// stopped. Empty sessions are not in it.
    pub struct Left {
        pub foreground: Option<String>,
        pub background: Vec<String>,
    }
}

#[cfg(test)]
mod exit_output_tests {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn exit_hints_work_on_a_pty_without_newline_translation() {
        use std::io::{Read, Write};
        use std::os::fd::FromRawFd;
        let mut master = -1;
        let mut slave = -1;
        // Private pseudo-terminal: never change the user's real terminal.
        // SAFETY: openpty writes two descriptor slots; optional name/mode/size are null.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        // SAFETY: openpty succeeded; each fresh descriptor gets one owning File.
        let mut master = unsafe { std::fs::File::from_raw_fd(master) };
        let mut slave_file = unsafe { std::fs::File::from_raw_fd(slave) };
        let mut modes = std::mem::MaybeUninit::<libc::termios>::uninit();
        assert_eq!(unsafe { libc::tcgetattr(slave, modes.as_mut_ptr()) }, 0);
        let mut modes = unsafe { modes.assume_init() };
        modes.c_oflag &= !libc::OPOST;
        assert_eq!(unsafe { libc::tcsetattr(slave, libc::TCSANOW, &modes) }, 0);
        let lines = super::exit_resume_hints("atomcode", Some("front"), &["back".into()], true);
        let output = super::exit_resume_output(&lines, true);
        slave_file.write_all(output.as_bytes()).unwrap();
        slave_file.flush().unwrap();
        let mut received = vec![0; output.len()];
        master.read_exact(&mut received).unwrap();
        assert_eq!(
            received,
            format!("\r\n{}\r\n{}\r\n", lines[0], lines[1]).as_bytes()
        );
    }
    #[test]
    fn tty_hints_reset_each_line_and_finish_at_column_zero() {
        let hints = super::exit_resume_hints(
            "atomcode",
            Some("front"),
            &["back".into(), "front".into()],
            false,
        );
        assert_eq!(hints.len(), 2);
        let output = super::exit_resume_output(&hints, true);
        assert_eq!(output, format!("\r\n{}\r\n{}\r\n", hints[0], hints[1]));
        assert!(!output.replace("\r\n", "").contains('\n'));
        let redirected = super::exit_resume_output(&hints, false);
        assert!(!redirected.contains('\r'));
        assert!(redirected.ends_with('\n'));
        assert!(super::exit_resume_output(&[], true).is_empty());
    }
}

/// Host-owned automation is offered only where a person can approve changes.
pub fn automation_agent_config(
    cfg: &atomcode_coding::CodingRuntimeConfig,
) -> atomcode_coding::CodingAgentConfig {
    let mut agent = cfg.agent_config();
    agent.follow_up_service = Some(std::sync::Arc::new(
        atomcode_schedule::service::Service::new(
            atomcode_schedule::Store::new(cfg.dirs.user().join("followups")),
            None,
        ),
    ));
    if cfg.interactive {
        agent.automation = Some(std::sync::Arc::new(
            atomcode_schedule::service::Service::system(cfg.dirs.user().join("schedules")),
        ));
    }
    agent
}
