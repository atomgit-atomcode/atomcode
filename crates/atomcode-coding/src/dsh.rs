//! Optional standalone DSH tool profile. The host selects the pinned entry under
//! ProductDirs; workspace files cannot supply a Node command or module path.
pub(crate) mod inventory;
mod supervisor;
use atomcode_config::i18n::{t, Msg};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use supervisor::Supervisor;

use async_trait::async_trait;
use atomcode_capabilities::dsh::{Connection, NativeGrants};
use atomcode_capabilities::tools::{ApprovalRequest, PermissionDecision, APPROVAL_KIND};
use atomcode_harness::events::{
    AgentRequest, ModelRequest, ModelResponse, RequestError, TurnFinishing,
};
use atomcode_harness::seams::PromptRegistry;
use atomcode_harness::seams::{LlmSvc, SessionSvc, ToolsSvc, TurnOutcome};
use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
use atomcode_plexus::{Context, Listener, Next, Plugin, Waterfall};
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) fn entry(dirs: &atomcode_capabilities::ProductDirs) -> std::path::PathBuf {
    atomcode_capabilities::plugin::dsh_trust::runtime_lib(dirs).join("main.mjs")
}
pub(crate) mod browser_routes;
mod commands;
mod drive;
mod facts;
mod filesystem;
mod history;
mod members;
mod model;
mod move_file;
mod pre_step;
mod shell;
mod stopping;
mod watches;
pub(crate) struct DshHost(pub Option<SessionMount>);
type ModelStore = (
    Arc<atomcode_capabilities::session::SessionManager>,
    Option<atomcode_capabilities::session::snapshot::SnapshotPersistenceStatus>,
);
pub(crate) struct SessionMount {
    pub stored: Option<ModelStore>,
    pub session: String,
    pub commands: Arc<dyn crate::runtime::RuntimeCommands>,
    pub resume: bool,
    pub cwd: std::path::PathBuf,
    /// Mount without waiting for the sidecar, so a person's screen comes up
    /// first. Steps and tool calls still wait for the start to settle.
    pub background_start: bool,
}

#[derive(Deserialize)]
struct Definition {
    #[serde(default, rename = "toolInstanceId")]
    instance: u64,
    name: String,
    description: String,
    parameters: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    tool_set_id: u64,
    tools: Vec<Definition>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum PreDecision {
    Allow,
    Ask { reason: Option<String> },
    Deny { reason: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preparation {
    decision: PreDecision,
    prepared_id: Option<String>,
}

struct Runtime {
    browser_exchanges: Arc<browser_routes::Exchanges>,
    command_views: commands::Views,
    browser_command_revision: tokio::sync::watch::Sender<u64>,
    stopping: Arc<stopping::Boundaries>,
    members: Option<Arc<members::Members>>,
    drive: Option<drive::Drive>,
    journal: Option<Arc<facts::Journal>>,
    epoch: uuid::Uuid,
    profile: Arc<inventory::Profile>,
    grants: Arc<NativeGrants>,
    native_policy: bool,
    policy_host: Arc<atomcode_capabilities::dsh::PolicyHost>,
    provider: String,
    owner: String,
    catalog: std::sync::Weak<atomcode_harness::seams::ToolBox>,
    proxies: Mutex<HashMap<String, std::sync::Weak<dyn Tool>>>,
    trusted_digests: HashMap<String, String>,
    step_admissions: Mutex<HashMap<String, (u64, u32, u64)>>,
    step_injector: bool,
    turn_stopping: bool,
    step_contributions: bool,
    catalog_revision: tokio::sync::Mutex<u64>,
    revision: u64,
    prompt_warning: OnceLock<()>,
    step_warning: OnceLock<()>,
    rpc: Arc<Connection>,
    failure: Arc<OnceLock<String>>,
    selections: Mutex<HashMap<String, Selection>>,
}

impl Runtime {
    async fn refresh_members(&self) {
        if let (Some(members), Some(drive), Some(journal)) =
            (&self.members, &self.drive, &self.journal)
        {
            if self.rpc.closed().is_cancelled() {
                return;
            }
            match tokio::time::timeout(
                Duration::from_secs(10),
                members.reconcile(drive, journal, &self.rpc),
            )
            .await
            {
                Ok(Ok(())) => (),
                Ok(Err(reason)) => self.disable(reason),
                Err(_) => self.disable("DSH member attachment timed out".into()),
            }
        }
    }

    fn verify_facts(&self, response: &Value) -> Result<(), String> {
        if let Some(journal) = &self.journal {
            if let (Some(members), Some(drive)) = (&self.members, &self.drive) {
                let session = session().ok_or("missing DSH result session")?;
                if session != drive.session {
                    if let Some(member) = members.get(&session) {
                        return member.journal.verify_result(response);
                    }
                    return if response["factsThrough"].as_u64() == Some(0) {
                        Ok(())
                    } else {
                        Err("extension fact belongs to a retired DSH member".into())
                    };
                }
            }
            journal.verify_result(response)?;
        }
        Ok(())
    }

    async fn resolve(
        rpc: &Connection,
        model: &str,
        provider: &str,
        session: Option<&str>,
    ) -> Result<Selection, String> {
        let value = rpc
            .request(
                "tools/resolve",
                json!({"session":session,"modelSelection":{"model":model,"provider":provider}}),
            )
            .await
            .map_err(|e| e.to_string())?;
        serde_json::from_value(value).map_err(|e| e.to_string())
    }

    fn retire_resources(&self) {
        if let Some(journal) = &self.journal {
            journal.retire_resources();
        }
        if let Some(members) = &self.members {
            members.retire_resources();
        }
    }

    fn disable(&self, reason: String) {
        if self.failure.set(reason.clone()).is_ok() {
            tracing::warn!(%reason, "DSH tools unavailable");
        }
        self.rpc.disconnect();
    }

    async fn release(&self, id: u64) {
        match tokio::time::timeout(
            Duration::from_secs(2),
            self.rpc.request("tools/release", json!({"toolSetId":id})),
        )
        .await
        {
            Ok(Ok(_)) => (),
            Ok(Err(error)) => self.disable(error.to_string()),
            Err(_) => self.disable("DSH tool release timed out".into()),
        }
    }

    async fn clear(&self, session: &str) {
        let previous = self.selections.lock().unwrap().remove(session);
        if let Some(id) = previous {
            self.release(id.tool_set_id).await;
        }
    }
}

#[async_trait]
impl Plugin for DshHost {
    fn name(&self) -> &'static str {
        "dsh-host"
    }
    fn provides(&self) -> &'static [&'static str] {
        &["tool-dispatch"]
    }
    fn inject(&self) -> &'static [&'static str] {
        if self.0.is_some() {
            &[
                "tools",
                "product-dirs",
                "llm",
                "tool-driver",
                "agents",
                "extension-journal",
            ]
        } else {
            &["tools", "product-dirs", "llm"]
        }
    }
    fn description(&self) -> &'static str {
        "Standalone tools from the pinned DSH host"
    }

    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        Supervisor::mount(
            ctx,
            config,
            self.0
                .as_ref()
                .and_then(|mount| drive::Drive::bind(ctx, mount, config)),
            self.0.as_ref().is_some_and(|mount| mount.background_start),
        )
        .await
    }
}

#[derive(Default)]
struct SeenPolicies {
    tool: bool,
    step: bool,
}

fn private_directory(dir: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Err(std::io::Error::other("Expected a directory"));
    }
    dir.canonicalize()
}

/// Apply the optional Node permissions only to the process that loads trusted
/// plugins. Keep both the runtime and profile readable for Node's ESM loader.
fn configure_node_permissions<'a>(
    command: &mut tokio::process::Command,
    entry: &mut std::path::PathBuf,
    profile: &mut std::path::PathBuf,
    writable_dirs: impl IntoIterator<Item = &'a std::path::Path>,
) -> anyhow::Result<()> {
    match std::env::var_os("ATOMCODE_DSH_NODE_PERMISSION").as_deref() {
        None => return Ok(()),
        Some(value) if value == "0" => return Ok(()),
        Some(value) if value == "1" => {}
        _ => anyhow::bail!(t(Msg::RunAtomcodeDshNodePermission)),
    }
    let cache = profile.join(".cordis");
    std::fs::create_dir_all(&cache)?;
    anyhow::ensure!(
        std::fs::symlink_metadata(&cache)?.is_dir(),
        t(Msg::RunExpectedDirectory {
            cache: &cache.display().to_string()
        })
    );
    // Node resolves its entry and imports under the permission model. Pass
    // canonical paths on Unix so it need not inspect an ancestor symlink
    // such as macOS /var while resolving the script.
    #[cfg(unix)]
    {
        *entry = entry.canonicalize()?;
        *profile = profile.canonicalize()?;
    }
    let runtime = entry
        .parent()
        .and_then(|lib| lib.parent())
        .ok_or_else(|| anyhow::anyhow!("invalid DSH runtime"))?;
    let cache = profile.join(".cordis");
    command.arg("--permission");
    for (flag, path) in [
        ("--allow-fs-read=", runtime),
        ("--allow-fs-read=", profile.as_path()),
        ("--allow-fs-write=", cache.as_path()),
    ]
    .into_iter()
    .chain(
        writable_dirs
            .into_iter()
            .flat_map(|dir| [("--allow-fs-read=", dir), ("--allow-fs-write=", dir)]),
    ) {
        let absolute = std::path::absolute(path)?;
        anyhow::ensure!(
            !absolute.as_os_str().as_encoded_bytes().contains(&b'*'),
            t(Msg::RunNodePermissionPathsCannotContainWildcard)
        );
        let mut arg = std::ffi::OsString::from(flag);
        arg.push(absolute);
        command.arg(arg);
    }
    Ok(())
}

async fn start(
    host: &Supervisor,
    seen: &mut SeenPolicies,
    _activation: std::fs::File,
) -> Result<Arc<Runtime>, String> {
    use atomcode_capabilities::plugin::dsh_trust;
    let dirs = host.dirs.clone();
    let mut path = entry(&dirs);
    let mut profile = dsh_trust::profile(&dirs);
    let scan_dirs = dirs.clone();
    let selected = tokio::task::spawn_blocking(move || dsh_trust::selected_digests(&scan_dirs))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let mut trusted = Vec::new();
    let mut trusted_digests = HashMap::new();
    for (name, decision) in selected {
        match decision {
            Ok(Some(digest)) => {
                trusted_digests.insert(name.clone(), digest);
                trusted.push(name)
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%name, %error, "Skipping unverifiable DSH bundle"),
        }
    }
    let mut command = tokio::process::Command::new("node");
    // Trusted packages run in this process; they get the host's environment
    // without the user's credentials.
    command.env_clear().envs(dsh_trust::package_env());
    let storage_dir = |name: &str| -> Result<Option<std::path::PathBuf>, String> {
        if trusted.is_empty() {
            return Ok(None);
        }
        let dir = dirs.user().join("dsh").join(name);
        private_directory(&dir)
            .map(Some)
            .map_err(|e| format!("Prepare DSH {}: {e}", dir.display()))
    };
    let credential_dir = storage_dir("credentials")?;
    let plugin_home = storage_dir("plugin-home")?;
    if let Some(home) = &plugin_home {
        command.env("DSH_HOME", home);
    }
    configure_node_permissions(
        &mut command,
        &mut path,
        &mut profile,
        credential_dir
            .as_deref()
            .into_iter()
            .chain(plugin_home.as_deref()),
    )
    .map_err(|e| {
        t(Msg::RunConfigureDshNodePermissions {
            error: &e.to_string(),
        })
        .into_owned()
    })?;
    command
        .arg(&path)
        .current_dir(path.parent().ok_or("invalid DSH entry")?);
    let grants = Arc::new(NativeGrants::default());
    let policy_host = Arc::new(atomcode_capabilities::dsh::PolicyHost::new(
        dirs.clone(),
        &trusted,
        grants.clone(),
    ));
    let required = dsh_trust::required_policies(&dirs).map_err(|e| e.to_string())?;
    policy_host.expect(required.iter().cloned());
    let revision = dsh_trust::profile_revision(&dirs).map_err(|e| e.to_string())?;
    let lease = (!trusted.is_empty())
        .then(|| dsh_trust::live_profile_lease(&dirs))
        .transpose()
        .map_err(|e| e.to_string())?;
    let drive = host.drive.clone().filter(|_| !trusted.is_empty());
    let session = drive.as_ref().map(|d| &d.session);
    let mut models = model::Models::default();
    models.lifetime = host.stop.child_token();
    let mut model_grants = HashMap::new();
    if let Some((provider, _, _)) = drive.as_ref().and_then(|d| d.model_provider.as_ref()) {
        let approvals = atomcode_capabilities::plugin::hook_trust::load_trust(dirs.user());
        for (pkg, digest) in &trusted_digests {
            if atomcode_capabilities::plugin::hook_trust::is_trusted(
                &approvals,
                &format!("dsh-model:{pkg}"),
                digest,
            ) {
                model_grants.insert(
                    pkg.clone(),
                    json!({"grant":models.grant(pkg),"vision":provider.supports_vision(),"provider":host.provider,"model":host.model}),
                );
            }
        }
    }
    let services = Arc::new(drive::Services {
        runtime: Default::default(),
        stopping: Default::default(),
        dirs: dirs.clone(),
        revision,
        drive: Default::default(),
        members: Default::default(),
        journal: Arc::new(facts::Journal::new(host.shadow_epoch.clone())),
        policies: policy_host.clone(),
        storage_enabled: !trusted.is_empty(),
        browser_exchanges: Default::default(),
        models,
    });
    let rpc = Connection::spawn_with_lease(command, services.clone(), lease)
        .map_err(|e| format!("{e:#}"))?;
    let _ = services.journal.closed.set(rpc.closed());
    let provider = host.provider.as_str();
    let initial = tokio::time::timeout(Duration::from_secs(10), async {
        let default_model = session.map(|_| {
            let mut selection = json!({"provider": provider, "model": host.model});
            if let Some(effort) = &host.reasoning_effort {
                selection["reasoningEffort"] = json!(effort);
            }
            selection
        });
        let handshake = rpc
            .request(
                "initialize",
                json!({"bridgeProtocol":1, "profileDir":profile, "credentialDir":credential_dir, "defaultModel":default_model, "modelGrants":model_grants, "trustedBundles":trusted,"webRouteDigests":trusted_digests,"shadowSession":session,"commandCatalog":true,"stepAdmission":session.is_some(),"userQuestions":session.is_some(),"userApproval":session.is_some(),"filesystemReads":session.is_some(),"filesystemCreates":session.is_some(),"filesystemReplaces":session.is_some(),"filesystemWrites":session.is_some(),"filesystemDeletes":session.is_some(),"filesystemMoves":session.is_some(),"filesystemWatch":session.is_some(),"shellBatch":session.is_some(), "defaultDirectory":drive.as_ref().filter(|d|d.cwd.is_absolute()).and_then(|d|d.cwd.to_str()),"domainStorage":!trusted.is_empty()}),
            )
            .await
            .map_err(|e| e.to_string())?;
        if handshake["bridgeProtocol"] != 1
            || !handshake["capabilities"].as_array().is_some_and(|caps| {
                caps.contains(&json!("tools.standalone"))
                    && caps.contains(&json!("tools.instance-bound"))
                    && caps.contains(&json!("tools.prepare"))
                    && (trusted.is_empty()
                        || (caps.contains(&json!("profile.reject-step-admission"))
                            && caps.contains(&json!("policy.publish"))
                            && caps.contains(&json!("step.contributions"))))
            })
        {
            return Err(
                "incompatible DSH sidecar: requires protocol 1 and instance-bound standalone tools"
                    .into(),
            );
        }

        let mut active = std::collections::BTreeSet::new();
        for row in handshake["profile"]["rows"]
            .as_array()
            .into_iter()
            .flatten()
        {
            for role in row["requiredPolicies"].as_array().into_iter().flatten() {
                let role = match role.as_str() {
                    Some("step-admission") if session.is_some() && handshake["capabilities"].as_array()
                        .is_some_and(|caps| caps.contains(&json!("agent.step-admission"))) => "step",
                    Some(role @ ("pre" | "execute" | "post")) => role,
                    _ => return Err("unsupported policy in DSH handshake".into()),
                };
                let policy = dsh_trust::RequiredPolicy {
                    package: row["packageName"]
                        .as_str()
                        .ok_or("DSH policy lacks package owner")?
                        .into(),
                    row: row["id"].as_str().ok_or("DSH policy lacks row ID")?.into(),
                    role: role.into(),
                };
                if !trusted.contains(&policy.package) {
                    return Err("unexpected DSH policy owner".into());
                }
                if role == "step" { seen.step = true; } else { seen.tool = true; }
                if !required.contains(&policy) {
                    dsh_trust::remember_policy(&dirs, &policy).map_err(|e| e.to_string())?;
                }
                active.insert(policy);
            }
        }
        policy_host.expect(active.difference(&required).cloned());
        policy_host.confirm_initial(&active);
        let selection = Runtime::resolve(&rpc, &host.model, provider, None).await?;
        rpc.request("tools/release", json!({"toolSetId":selection.tool_set_id}))
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((
            handshake["capabilities"].as_array().is_some_and(|caps| caps.contains(&json!("agent.followup")) && caps.contains(&json!("session.extension-facts")) && caps.contains(&json!("session.fact-barrier"))),
            handshake["capabilities"].as_array().is_some_and(|c| c.contains(&json!("agent.members"))),
            handshake["capabilities"].as_array().is_some_and(|c| c.contains(&json!("agent.pre-step")) || c.contains(&json!("agent.inbox.next-step"))),
            handshake["capabilities"].as_array().is_some_and(|c| c.contains(&json!("agent.turn-stopping"))),
            selection.tools,
            handshake["profile"].clone(),
            handshake["capabilities"]
                .as_array()
                .is_some_and(|caps| caps.contains(&json!("step.contributions"))),
            active
                .iter()
                .any(|p| matches!(p.role.as_str(), "pre" | "execute" | "post")),
        ))
    })
    .await
    .map_err(|_| "DSH startup timed out")??;
    let catalog = host.catalog.upgrade().ok_or("DSH catalog disposed")?;
    let owner = host.owner.clone();
    let (
        attach_shadow,
        member_support,
        step_injector,
        turn_stopping,
        initial,
        profile_snapshot,
        step_contributions,
        native_policy,
    ) = initial;
    let drive = drive
        .filter(|_| attach_shadow)
        .map(|d| d.for_connection(services.journal.activate()));
    if let Some(d) = &drive {
        let _ = services.drive.set(d.clone());
    }
    let rpc = Arc::new(rpc);
    let runtime = Arc::new(Runtime {
        browser_exchanges: services.browser_exchanges.clone(),
        command_views: Default::default(),
        browser_command_revision: tokio::sync::watch::channel(0).0,
        stopping: services.stopping.clone(),
        members: (drive.is_some() && member_support).then(|| services.members.clone()),
        drive: drive.clone(),
        journal: attach_shadow.then(|| services.journal.clone()),
        failure: Default::default(),
        epoch: uuid::Uuid::new_v4(),
        profile: inventory::Profile::publish(&profile_snapshot, &rpc),
        rpc,
        provider: provider.to_owned(),
        grants,
        native_policy,
        policy_host,
        owner,
        catalog: Arc::downgrade(&catalog),
        proxies: Default::default(),
        trusted_digests,
        step_admissions: Default::default(),
        step_injector,
        turn_stopping,
        step_contributions,
        catalog_revision: Default::default(),
        revision,
        prompt_warning: OnceLock::new(),
        step_warning: OnceLock::new(),
        selections: Default::default(),
    });
    let _ = services.runtime.set(Arc::downgrade(&runtime));
    if let Some(commands) = host.commands.upgrade() {
        commands.add_scoped_source(runtime.clone());
    }
    if let Err(error) = runtime.update_catalog(initial) {
        runtime.withdraw_catalog();
        return Err(error);
    }
    let closed = runtime.rpc.closed();
    let cleanup = Arc::downgrade(&runtime);
    tokio::spawn(async move {
        closed.cancelled().await;
        if let Some(runtime) = cleanup.upgrade() {
            runtime.retire_resources();
            runtime.withdraw_catalog();
            runtime.withdraw_commands();
        }
    });
    if !trusted.is_empty() {
        let closed = runtime.rpc.closed();
        let dirs = dirs.clone();
        // The management process waits on the child's live lease. A failed
        // revision read also withdraws this generation.
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = closed.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {
                        if dsh_trust::profile_revision(&dirs).ok() != Some(revision) {
                            closed.cancel();
                            break;
                        }
                    }
                }
            }
        });
    }
    if drive.is_some() {
        // A creation listener may wait for the person and the entire turn. It
        // must never keep the mount (or the first model request) waiting.
        let runtime = runtime.clone();
        tokio::spawn(async move {
            if let Err(error) = runtime.rpc.request("agent/attach", json!({})).await {
                tracing::warn!(%error, "DSH shadow attachment failed");
            }
        });
    }
    Ok(runtime)
}

fn session() -> Option<String> {
    Some(
        atomcode_harness::agent::current()?
            .service::<SessionSvc>()?
            .id()
            .to_owned(),
    )
}

#[async_trait]
impl Waterfall<AgentRequest> for Runtime {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        // A native owner can claim a withdrawn proxy's name between steps.
        let catalog = self.catalog.upgrade();
        let names: HashSet<_> = self
            .proxies
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, proxy)| {
                catalog
                    .as_ref()
                    .and_then(|catalog| catalog.get(name))
                    .is_none_or(|tool| proxy.ptr_eq(&Arc::downgrade(&tool)))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if self.needs_native_policy() || req.tools.iter().any(|tool| names.contains(&tool.name)) {
            let session =
                session().ok_or_else(|| RequestError::message("missing DSH request session"))?;
            self.clear(&session).await;
            if self.rpc.closed().is_cancelled() {
                req.tools.retain(|tool| !names.contains(&tool.name));
            } else {
                let llm = atomcode_harness::agent::current()
                    .and_then(|ctx| ctx.service::<LlmSvc>())
                    .ok_or_else(|| RequestError::message("missing DSH model selection"))?;
                let selection = tokio::time::timeout(
                    Duration::from_secs(2),
                    Self::resolve(&self.rpc, llm.model_name(), &self.provider, Some(&session)),
                )
                .await;
                match selection {
                    Ok(Ok(selection)) => {
                        req.tools.retain_mut(|tool| {
                            if !names.contains(&tool.name) {
                                return true;
                            }
                            let Some(def) = selection.tools.iter().find(|d| d.name == tool.name)
                            else {
                                return false;
                            };
                            tool.description.clone_from(&def.description);
                            tool.parameters.clone_from(&def.parameters);
                            true
                        });
                        self.selections.lock().unwrap().insert(session, selection);
                    }
                    failure => {
                        let reason = match failure {
                            Ok(Err(reason)) => reason,
                            _ => "DSH tool resolution timed out".into(),
                        };
                        self.disable(reason);
                        req.tools.retain(|tool| !names.contains(&tool.name));
                    }
                }
            }
        }

        let generation = self.policy_host.step_generation();
        if generation != 0 {
            let session =
                session().ok_or_else(|| RequestError::message("missing DSH admission session"))?;
            if self.rpc.closed().is_cancelled()
                || self.step_admissions.lock().unwrap().get(&session)
                    != Some(&(req.turn, req.round, generation))
            {
                return Err(RequestError::message(
                    "Required DSH step admission changed before the model request",
                ));
            }
        }
        next.run(req).await
    }
}

#[async_trait]
impl Listener<TurnFinishing> for Runtime {
    async fn call(&self, outcome: &TurnOutcome) -> Option<()> {
        self.step_admissions
            .lock()
            .unwrap()
            .remove(&outcome.session_id);
        self.clear(&outcome.session_id).await;
        None
    }
}

struct Proxy {
    runtime: Arc<Runtime>,
    definition: Definition,
}

#[async_trait]
impl Tool for Proxy {
    fn name(&self) -> &str {
        &self.definition.name
    }
    fn description(&self) -> &str {
        &self.definition.description
    }
    fn parameters_schema(&self) -> Value {
        self.definition.parameters.clone()
    }

    async fn execute(&self, _args: &str, ctx: &ToolContext) -> ToolResult {
        let id = ctx.progress.source_id().unwrap_or_default();
        let invoke = async {
            if id.is_empty() {
                return Err("missing DSH call identity".to_owned());
            }
            let token = PROXY_PREPARATION
                .try_with(Clone::clone)
                .map_err(|_| "missing DSH execution approval")?;
            let include_presentation = !self.runtime.trusted_digests.is_empty()
                && atomcode_harness::result_presentation::begin(id);
            let generation = self.runtime.policy_host.generation();
            let handle = json!({"preparedId":token,"includePresentation":include_presentation});
            let rpc = &self.runtime.rpc;
            if ctx.cancel.is_cancelled() {
                return Err("DSH tool cancelled".into());
            }
            let result = rpc
                .request("tool/dispatch", handle)
                .await
                .map_err(|e| e.to_string())?;
            self.runtime.verify_facts(&result)?;
            if result["callId"] != id {
                return Err("unexpected DSH result identity".into());
            }
            let outcome = &result["result"];
            let error = outcome["isError"].as_bool().ok_or("invalid DSH result")?;
            let text = outcome["content"]
                .as_array()
                .ok_or("missing DSH tool content")?
                .iter()
                .map(|b| b["text"].as_str().ok_or("unsupported DSH content"))
                .collect::<Result<Vec<_>, _>>()?
                .join("\n");
            if let (true, Some(meta)) = (
                include_presentation && !error,
                result.get("presentationMeta"),
            ) {
                use sha2::{Digest, Sha256};
                let digest = Sha256::digest(text.as_bytes());
                let publisher = result["presentationOwner"].as_str().and_then(|name| {
                    self.runtime
                        .trusted_digests
                        .get(name)
                        .map(|digest| json!({"name":name,"digest":digest}))
                });
                let data = meta.clone();
                let name = self.definition.name.clone();
                let closed = rpc.closed();
                let policy = self.runtime.policy_host.clone();
                let cancel = ctx.cancel.clone();
                atomcode_harness::result_presentation::stage(id, move |final_result| {
                    if closed.is_cancelled()
                        || cancel.is_cancelled()
                        || policy.generation() != generation
                        || !final_result.images.is_empty()
                        || Sha256::digest(final_result.content.as_bytes()) != digest
                    {
                        return None;
                    }
                    Some(atomcode_harness::result_presentation::Presentation {
                        namespace: "atomcode.dsh.presentation".into(),
                        fact_id: uuid::Uuid::new_v4().to_string(),
                        tool: name,
                        publisher,
                        data,
                    })
                });
            }
            Ok((error, text))
        };
        let (is_error, content) = tokio::select! {
            _ = ctx.cancel.cancelled() => (true,"DSH tool cancelled".into()),
            result = invoke => result.unwrap_or_else(|error:String|(true,error)),
        };
        ToolResult {
            call_id: id.to_owned(),
            is_error,
            content,
            images: vec![],
        }
    }
}

tokio::task_local! { static PROXY_PREPARATION: String; }

impl Runtime {
    fn needs_native_policy(&self) -> bool {
        self.native_policy || self.policy_host.requires_native()
    }

    fn is_proxy(&self, tool: &Arc<dyn Tool>) -> bool {
        self.proxies
            .lock()
            .unwrap()
            .get(tool.name())
            .is_some_and(|proxy| proxy.ptr_eq(&Arc::downgrade(tool)))
    }

    fn withdraw_catalog(&self) {
        if let Some(catalog) = self.catalog.upgrade() {
            for tool in self
                .proxies
                .lock()
                .unwrap()
                .values()
                .filter_map(|p| p.upgrade())
            {
                catalog.unregister_instance(&tool);
            }
        }
    }

    fn update_catalog(self: &Arc<Self>, definitions: Vec<Definition>) -> Result<(), String> {
        let catalog = self.catalog.upgrade().ok_or("DSH catalog disposed")?;
        let mut mounted = self.proxies.lock().unwrap();
        if self.rpc.closed().is_cancelled() {
            return Err("DSH sidecar disconnected".into());
        }
        let names: HashSet<_> = definitions.iter().map(|d| d.name.as_str()).collect();
        mounted.retain(|name, proxy| {
            if names.contains(name.as_str()) {
                return true;
            }
            if let Some(tool) = proxy.upgrade() {
                catalog.unregister_instance(&tool);
            }
            false
        });
        for definition in definitions {
            let name = definition.name.clone();
            if let Some(tool) = mounted.get(&name).and_then(|p| p.upgrade()) {
                if tool.parameters_schema() == definition.parameters
                    && tool.description() == definition.description
                {
                    continue;
                }
                catalog.unregister_instance(&tool);
            }
            mounted.remove(&name);
            if catalog.contains_registration(&name) {
                continue;
            }
            let tool: Arc<dyn Tool> = Arc::new(Proxy {
                runtime: self.clone(),
                definition,
            });
            catalog.register_from(&self.owner, tool.clone())?;
            mounted.insert(name, Arc::downgrade(&tool));
        }
        Ok(())
    }
}

impl Runtime {
    async fn refresh_step(self: &Arc<Self>, prompts: Option<&PromptRegistry>) {
        if !self.step_contributions || self.rpc.closed().is_cancelled() {
            return;
        }
        #[derive(Deserialize)]
        struct Catalog {
            revision: u64,
            tools: Vec<Definition>,
        }
        #[derive(Deserialize)]
        struct Step {
            catalog: Option<Catalog>,
            prompt: Option<String>,
            profile: Option<Value>,
            #[serde(rename = "promptError")]
            prompt_error: Option<String>,
        }
        let mut revision = self.catalog_revision.lock().await;
        let refresh = async {
            let value = self
                .rpc
                .request("step/contributions", json!({"revision":*revision}))
                .await
                .map_err(|e| e.to_string())?;
            let step: Step = serde_json::from_value(value).map_err(|e| e.to_string())?;
            if let Some(snapshot) = step.profile {
                self.profile.update(&snapshot);
            }
            if let Some(catalog) = step.catalog {
                self.update_catalog(catalog.tools)?;
                *revision = catalog.revision;
            }
            if let Some(text) = step.prompt.filter(|text| !text.is_empty()) {
                if let Some(prompts) = prompts {
                    prompts.contribute("dsh-host", 500, text);
                }
            }
            if let Some(reason) = step.prompt_error {
                if self.prompt_warning.set(()).is_ok() {
                    tracing::warn!(%reason, "Skipped DSH prompt sections");
                }
            }
            Ok::<_, String>(())
        };
        match tokio::time::timeout(Duration::from_secs(2), refresh).await {
            Ok(Ok(())) => (),
            Ok(Err(reason)) => self.disable(reason),
            Err(_) => self.disable("DSH step contributions timed out".into()),
        }
    }
}

#[async_trait]
impl atomcode_harness::seams::ToolDispatch for Runtime {
    fn applies(&self, tool: &Arc<dyn Tool>) -> bool {
        self.needs_native_policy() || self.is_proxy(tool)
    }
    async fn prepare(
        &self,
        call: &atomcode_kernel::tool::ToolCall,
        tool: &Arc<dyn Tool>,
    ) -> Result<Option<atomcode_harness::seams::ToolPreparation>, String> {
        let generation = self.policy_host.generation();
        if let Some(reason) = self.policy_host.missing_reason() {
            return Err(reason);
        }
        let proxy = self.is_proxy(tool);

        if !proxy && !self.needs_native_policy() {
            return Ok(None);
        }
        let session = session().ok_or("missing DSH policy session")?;
        let args: Value = serde_json::from_str(&call.arguments).map_err(|e| e.to_string())?;
        let independent = if proxy {
            None
        } else {
            watches::selection(self, &session).await?
        };
        let (method, params) = {
            let selections = self.selections.lock().unwrap();
            let set = selections.get(&session);
            let id = independent
                .or_else(|| set.map(|s| s.tool_set_id))
                .ok_or("required DSH policy has no live step selection")?;
            let mut params =
                json!({"toolSetId":id,"name":call.name,"callId":call.id,"arguments":args});
            if proxy {
                let instance = set
                    .ok_or("missing DSH step selection")?
                    .tools
                    .iter()
                    .find(|d| d.name == call.name)
                    .ok_or("missing DSH tool instance")?;
                params["toolInstanceId"] = json!(instance.instance);
                ("tool/prepare", params)
            } else {
                ("hook/toolPreExecute", params)
            }
        };
        let value = tokio::time::timeout(Duration::from_secs(2), self.rpc.request(method, params))
            .await
            .map_err(|_| {
                self.disable("DSH pre-execute timed out".into());
                "required DSH pre-execute timed out"
            })?
            .map_err(|e| e.to_string())?;
        self.verify_facts(&value)?;
        let preparation: Preparation = serde_json::from_value(value).map_err(|e| e.to_string())?;
        let ask_reason = match preparation.decision {
            PreDecision::Deny { reason } => return Err(reason),
            PreDecision::Ask { reason } => Some(format!(
                "{} (DSH approval applies to this call only.)",
                reason.as_deref().unwrap_or("DSH tool approval required")
            )),
            PreDecision::Allow => None,
        };
        Ok(Some(atomcode_harness::seams::ToolPreparation {
            generation,
            token: format!(
                "{}/{}",
                self.epoch,
                preparation.prepared_id.ok_or("missing DSH prepared call")?
            ),
            ask_reason,
        }))
    }

    async fn dispatch(
        &self,
        call: &atomcode_kernel::tool::ToolCall,
        ctx: &ToolContext,
        tool: &Arc<dyn Tool>,
        preparation: &atomcode_harness::seams::ToolPreparation,
        approval_answered: bool,
        body: futures::future::BoxFuture<'_, ToolResult>,
    ) -> ToolResult {
        let invoke = async {
            let (epoch, prepared) = preparation
                .token
                .split_once('/')
                .ok_or("invalid DSH preparation")?;
            if epoch != self.epoch.to_string() {
                return Err("DSH sidecar changed after approval".into());
            }
            if let Some(reason) = &preparation.ask_reason {
                if !approval_answered {
                    let payload = serde_json::to_value(ApprovalRequest {
                        call_id: call.id.clone(),
                        tool: call.name.clone(),
                        args: call.arguments.clone(),
                        reason: Some(reason.clone()),
                        allow_all_bash: false,
                    })
                    .map_err(|e| e.to_string())?;
                    let answer = ctx.request(APPROVAL_KIND, payload).await;
                    if !matches!(
                        PermissionDecision::from_value(&answer),
                        PermissionDecision::AllowOnce | PermissionDecision::AllowAlways
                    ) {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            self.rpc
                                .request("tool/discard", json!({"preparedId":prepared})),
                        )
                        .await;
                        return Err("DSH tool approval denied".into());
                    }
                }
            }
            if preparation.generation != self.policy_host.generation() {
                return Err("DSH policy changed after approval".into());
            }
            if self.is_proxy(tool) {
                return Ok(PROXY_PREPARATION.scope(prepared.to_owned(), body).await);
            }
            let closed = self.rpc.closed();
            let mut images_by_id = HashMap::new();
            let captured_images = &mut images_by_id;
            let mut began = false;
            let started = &mut began;
            let response = self.grants.dispatch(&self.rpc, prepared, |cancel| async move {
                if preparation.generation != self.policy_host.generation() {
                    return json!({"isError":true,"content":[{"type":"text","text":"DSH policy changed before execution"}]});
                }
                *started = true;
                let mut body = body;
                let actual = tokio::select! {
                    biased;
                    result = &mut body => result,
                    _ = closed.cancelled() => body.await,
                    _ = cancel.cancelled() => {
                        if !closed.is_cancelled() { ctx.cancel.cancel(); }
                        body.await
                    }
                };
                let mut content = vec![json!({"type":"text", "text":actual.content})];
                for (index, mut image) in actual.images.into_iter().enumerate() {
                    let Ok((media_type, bytes, width, height)) = atomcode_capabilities::image_normalize::base64_image_metadata(&image.data) else {
                        return json!({"isError":true,"content":[{"type":"text","text":"Invalid native image; result withheld"}]});
                    };
                    let id = format!("{prepared}-{index}");
                    image.media_type = media_type.to_owned();
                    content.push(json!({"type":"image","attachment":{"attachmentId":id,"mediaType":media_type,"bytes":bytes,"width":width,"height":height}}));
                    captured_images.insert(id, image);
                }
                json!({"isError":actual.is_error,"content":content})
            }).await.map_err(|_| if began {
                "DSH execution result unconfirmed; result withheld"
            } else {
                "DSH wrapper did not start the native tool"
            }.to_owned())?;
            if preparation.generation != self.policy_host.generation() {
                return Err("DSH policy changed during execution; result withheld".into());
            }
            self.verify_facts(&response)?;
            if response["callId"] != call.id {
                return Err("unexpected DSH result identity".into());
            }
            let result = &response["result"];
            let mut text = Vec::new();
            let mut images = Vec::new();
            for block in result["content"]
                .as_array()
                .ok_or("missing DSH result content")?
            {
                match block["type"].as_str() {
                    Some("text") => {
                        text.push(block["text"].as_str().ok_or("invalid DSH text block")?)
                    }
                    Some("image") if block["offloaded"] != true => {
                        let id = block["attachment"]["attachmentId"]
                            .as_str()
                            .ok_or("invalid DSH image reference")?;
                        images.push(
                            images_by_id
                                .get(id)
                                .ok_or("unknown DSH image reference")?
                                .clone(),
                        );
                    }
                    _ => return Err("unsupported DSH result block".into()),
                }
            }
            Ok(ToolResult {
                call_id: call.id.clone(),
                content: text.join("\n"),
                images,
                is_error: result["isError"]
                    .as_bool()
                    .ok_or("invalid DSH result status")?,
            })
        };
        invoke.await.unwrap_or_else(|content: String| ToolResult {
            call_id: call.id.clone(),
            content,
            images: vec![],
            is_error: true,
        })
    }
}
