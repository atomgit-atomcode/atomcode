//! Read-only view of DSH hosts mounted by runtimes in this process. Weak
//! references let a driver list them without owning any session or sidecar.
use super::Supervisor;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};

use atomcode_capabilities::{plugin::dsh_trust, ProductDirs};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

static HOSTS: Mutex<Vec<Weak<Supervisor>>> = Mutex::new(Vec::new());

pub(super) fn register(host: &Arc<Supervisor>) {
    let mut hosts = HOSTS.lock().unwrap();
    hosts.retain(|h| h.strong_count() > 0);
    hosts.push(Arc::downgrade(host));
}

pub(super) fn supervisors(dirs: &ProductDirs) -> Vec<Arc<Supervisor>> {
    HOSTS
        .lock()
        .unwrap()
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|h| h.dirs.user() == dirs.user() && !h.stopped())
        .collect()
}

#[derive(Default)]
struct PackageRows {
    active: bool,
    details: Vec<String>,
}

pub(super) struct Profile {
    states: Mutex<BTreeMap<String, PackageRows>>,
    closed: CancellationToken,
}

impl Profile {
    pub(super) fn publish(
        snapshot: &serde_json::Value,
        rpc: &Arc<atomcode_capabilities::dsh::Connection>,
    ) -> Arc<Self> {
        let profile = Arc::new(Self {
            states: Default::default(),
            closed: rpc.closed(),
        });
        profile.update(snapshot);
        profile
    }

    pub(super) fn update(&self, snapshot: &serde_json::Value) {
        let mut states: BTreeMap<String, PackageRows> = BTreeMap::new();
        for row in snapshot["rows"].as_array().into_iter().flatten() {
            if let (Some(pkg), Some(id), Some(state)) = (
                row["packageName"].as_str(),
                row["id"].as_str(),
                row["state"].as_str(),
            ) {
                let package = states.entry(pkg.into()).or_default();
                package.active |= state == "active";
                package
                    .details
                    .push(if let Some(missing) = row["missing"].as_array() {
                        format!(
                            "{id}: {state} ({})",
                            missing
                                .iter()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    } else {
                        format!("{id}: {state}")
                    });
            }
        }
        for rejected in snapshot["rejected"].as_array().into_iter().flatten() {
            if let (Some(pkg), Some(reason)) = (
                rejected["packageName"].as_str(),
                rejected["reason"].as_str(),
            ) {
                states
                    .entry(pkg.into())
                    .or_default()
                    .details
                    .push(format!("rejected: {reason}"));
            }
        }
        *self.states.lock().unwrap() = states;
    }

    pub(super) fn active_packages(&self) -> Vec<String> {
        self.states
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, rows)| rows.active && name.as_str() != "cordis.patch.yml")
            .map(|(name, _)| name.clone())
            .collect()
    }
}

#[derive(Serialize)]
pub struct DshPackageStatus {
    pub name: String,
    pub trusted: bool,
    pub installed_digest: Option<String>,
    pub trusted_digest: Option<String>,
    pub model_allowed: bool,
    pub has_web_client: bool,
    pub missing_runtime: bool,
    pub error: Option<String>,
    pub runtime: BTreeSet<String>,
}

pub fn dsh_packages(dirs: &ProductDirs) -> Result<Vec<DshPackageStatus>, String> {
    let bundles = dsh_trust::bundle_digests(dirs).map_err(|e| e.to_string())?;
    let grants = atomcode_capabilities::plugin::hook_trust::load_trust(dirs.user());
    let missing_runtime = !bundles.is_empty() && !super::entry(dirs).is_file();
    let hosts: Vec<_> = supervisors(dirs)
        .into_iter()
        .filter_map(|h| h.live().map(|r| r.profile.clone()))
        .collect();
    Ok(bundles
        .into_iter()
        .map(|(name, trust)| {
            let mut runtime = BTreeSet::new();
            for host in &hosts {
                let states = host.states.lock().unwrap();
                if !host.closed.is_cancelled() {
                    if let Some(messages) = states.get("cordis.patch.yml") {
                        runtime.extend(
                            messages
                                .details
                                .iter()
                                .map(|reason| format!("cordis.patch.yml: {reason}")),
                        );
                    }
                }
                if let Some(states) = states.get(&name) {
                    if host.closed.is_cancelled() {
                        runtime.insert("disconnected".into());
                    } else {
                        runtime.extend(states.details.iter().cloned());
                    }
                }
            }
            let installed_digest = trust.as_ref().ok().map(|bundle| bundle.digest.clone());
            let trusted_digest = installed_digest
                .clone()
                .filter(|_| trust.as_ref().is_ok_and(|bundle| bundle.trusted));
            DshPackageStatus {
                missing_runtime,
                has_web_client: trust.is_ok()
                    && dsh_trust::has_web_client(dirs, &name).unwrap_or(false),
                model_allowed: trusted_digest.as_ref().is_some_and(|digest| {
                    atomcode_capabilities::plugin::hook_trust::is_trusted(
                        &grants,
                        &format!("dsh-model:{name}"),
                        digest,
                    )
                }),
                trusted: trusted_digest.is_some(),
                installed_digest,
                trusted_digest,
                name,
                error: trust.err().map(|e| e.to_string()),
                runtime,
            }
        })
        .collect())
}

#[derive(Serialize)]
pub struct BrowserModule {
    name: String,
    digest: String,
    source: String,
}

#[derive(Default, Serialize)]
pub struct BrowserModules {
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<uuid::Uuid>,
    modules: Vec<BrowserModule>,
    script: String,
    style: String,
}

/// Discover only modules mounted for this live session. Their bytes are read
/// under current content approval; the sidecar supplies no executable response.
pub async fn dsh_browser_modules(
    dirs: ProductDirs,
    session: &str,
) -> Result<BrowserModules, String> {
    let mut matches: Vec<_> = supervisors(&dirs)
        .into_iter()
        .filter(|h| h.drive.as_ref().is_some_and(|d| d.session == session))
        .collect();
    if matches.len() > 1 {
        return Err("ambiguous DSH browser session".into());
    }
    let Some(host) = matches.pop() else {
        return Ok(BrowserModules::default());
    };
    let Some(rpc) = host.browser_connection().await? else {
        return Ok(BrowserModules::default());
    };
    let generation = host
        .live()
        .filter(|r| Arc::ptr_eq(&r.rpc, &rpc))
        .map(|r| r.epoch);
    let ids = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        rpc.request("browser/modules", serde_json::json!({"session":session})),
    )
    .await
    .map_err(|_| "DSH browser discovery timed out".to_owned())?
    .map_err(|e| e.to_string())?;
    let ids: Vec<String> = serde_json::from_value(ids).map_err(|e| e.to_string())?;
    let assets = tokio::task::spawn_blocking(move || -> Result<BrowserModules, String> {
        let mut modules = Vec::new();
        for name in ids {
            match dsh_trust::web_client_with_digest(&dirs, &name) {
                Ok((source, digest)) => modules.push(BrowserModule {
                    name,
                    source,
                    digest,
                }),
                Err(error) => {
                    tracing::warn!(%name,%error,"Skipping unavailable DSH browser module")
                }
            }
        }
        if modules.is_empty() {
            return Ok(BrowserModules::default());
        }
        let browser = dsh_trust::runtime_lib(&dirs).with_file_name("browser");
        let read = |name| {
            std::fs::read_to_string(browser.join(name))
                .map_err(|e| format!("DSH browser runtime: {e}"))
        };
        Ok(BrowserModules {
            generation,
            modules,
            script: read("tool-card.js")?,
            style: read("tool-card.css")?,
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    if rpc.closed().is_cancelled() {
        return Ok(BrowserModules::default());
    }
    Ok(assets)
}
