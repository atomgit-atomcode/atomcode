//! Content approval for npm bundles installed in the AtomCode DSH profile.
use atomcode_i18n::product::{t, Msg};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::hook_trust;
use crate::ProductDirs;

fn validate_name(name: &str) -> Result<()> {
    let valid_part = |part: &str| {
        part.as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.~".contains(&b))
    };
    let valid = match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, package)| valid_part(scope) && valid_part(package)),
        None => valid_part(name),
    };
    ensure!(valid && name.len() <= 214, t(Msg::CapInvalidNpmPackageName));
    Ok(())
}

/// Both host entry points ship in the same certified runtime directory.
pub fn runtime_lib(dirs: &ProductDirs) -> PathBuf {
    dirs.user()
        .join("dsh/runtime")
        .join(super::dsh_distribution::UPSTREAM.trim())
        .join(super::dsh_distribution::PIN.trim())
        .join("lib")
}

/// Install the runtime pinned by this build without changing the user's plugin profile.
pub fn install_runtime(dirs: &ProductDirs) -> Result<()> {
    let manager = super::dsh_distribution::ensure_installed(dirs)?;
    ensure!(
        manager.with_file_name("main.mjs").is_file(),
        t(Msg::CapIncompleteDshRuntime {
            dirs: &runtime_lib(dirs).display().to_string()
        })
    );
    Ok(())
}

pub fn profile(dirs: &ProductDirs) -> PathBuf {
    dirs.user().join("dsh/profiles/atomcode")
}

/// Keep the package selection and its bytes stable across verification and Loader startup.
pub fn lock_for_activation(dirs: &ProductDirs) -> Result<std::fs::File> {
    // A pending writer drains current readers before admitting another scan.
    let change = profile_lock_file(dirs, "change.lock")?;
    fs2::FileExt::try_lock_shared(&change).context(t(Msg::CapDshProfileBeingChanged))?;
    let file = profile_lock_file(dirs, "activation.lock")?;
    fs2::FileExt::try_lock_shared(&file).context(t(Msg::CapDshProfileBeingChanged))?;
    Ok(file)
}

struct ChangeLease {
    _activation: std::fs::File,
    _change: std::fs::File,
}

fn lock_for_change(dirs: &ProductDirs) -> Result<ChangeLease> {
    let change = profile_lock_file(dirs, "change.lock")?;
    wait_for_exclusive(&change, Duration::from_secs(5))
        .context(t(Msg::CapDshProfileBeingChanged))?;
    let file = profile_lock_file(dirs, "activation.lock")?;
    // Activation includes hashing the selected packages and a sidecar handshake
    // that can itself take up to ten seconds.
    wait_for_exclusive(&file, Duration::from_secs(20))
        .context(t(Msg::CapDshProfileBeingLoadedChanged))?;
    let next = profile_revision(dirs)?
        .checked_add(1)
        .context(t(Msg::CapDshProfileRevisionExhausted))?;
    crate::fs::atomic_write(
        &dirs.user().join("dsh/revision"),
        &next.to_le_bytes(),
        0o600,
    )?;
    // No new sidecar can acquire a lease while the activation lock is exclusive.
    // Wait for every prior process generation to quit before modifying its files.
    let live = profile_lock_file(dirs, "live.lock")?;
    wait_for_exclusive(&live, Duration::from_secs(5))
        .context(t(Msg::CapDshSidecarStillHoldsOldProfile))?;
    Ok(ChangeLease {
        _activation: file,
        _change: change,
    })
}

fn wait_for_exclusive(file: &std::fs::File, timeout: Duration) -> std::io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match fs2::FileExt::try_lock_exclusive(file) {
            Ok(()) => return Ok(()),
            Err(e)
                if e.raw_os_error() == fs2::lock_contended_error().raw_os_error()
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(e),
        }
    }
}

pub fn profile_revision(dirs: &ProductDirs) -> Result<u64> {
    match std::fs::read(dirs.user().join("dsh/revision")) {
        Ok(bytes) => Ok(u64::from_le_bytes(
            bytes
                .try_into()
                .ok()
                .context(t(Msg::CapInvalidDshProfileRevision))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}

pub fn live_profile_lease(dirs: &ProductDirs) -> Result<std::fs::File> {
    let file = profile_lock_file(dirs, "live.lock")?;
    fs2::FileExt::try_lock_shared(&file)?;
    Ok(file)
}

pub(super) fn profile_lock_file(dirs: &ProductDirs, name: &str) -> Result<std::fs::File> {
    let dir = dirs.user().join("dsh");
    std::fs::create_dir_all(&dir)?;
    Ok(std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))?)
}

/// Record dependency edges as well as their target bytes. This detects a
/// changed resolution even when both packages were already in the graph.
type DependencyGraph = BTreeMap<PathBuf, (String, BTreeMap<String, Option<PathBuf>>)>;

fn collect(
    modules: &Path,
    package: &Path,
    graph: &mut DependencyGraph,
    observe: Option<&mut dyn FnMut(&Path, &[u8])>,
) -> Result<()> {
    let key = package.strip_prefix(modules)?.to_owned();
    if graph.contains_key(&key) {
        return Ok(());
    }
    let manifest: Value = serde_json::from_slice(&std::fs::read(package.join("package.json"))?)?;
    let mut names = BTreeSet::new();
    for field in ["dependencies", "optionalDependencies", "peerDependencies"] {
        if let Some(value) = manifest.get(field) {
            names.extend(
                value
                    .as_object()
                    .context(t(Msg::CapInvalidNpmDependencies))?
                    .keys(),
            );
        }
    }
    let mut edges = BTreeMap::new();
    let mut children = Vec::new();
    for name in names {
        validate_name(name)?;
        let mut resolved = None;
        for ancestor in package.ancestors().take_while(|a| a.starts_with(modules)) {
            let base = if ancestor.ends_with("node_modules") {
                ancestor.to_owned()
            } else {
                ancestor.join("node_modules")
            };
            let candidate = base.join(name);
            match candidate.canonicalize() {
                Ok(target) => {
                    resolved = Some(target.strip_prefix(modules)?.to_owned());
                    children.push(target);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        edges.insert(name.clone(), resolved);
    }
    let hash = match observe {
        Some(f) => hook_trust::plugin_content_hash_with(package, f)?,
        None => hook_trust::plugin_content_hash(package)?,
    };
    graph.insert(key, (hash, edges));
    for child in children {
        collect(modules, &child, graph, None)?;
    }
    Ok(())
}

/// The manifest is data and can be inspected before the package is trusted.
pub fn has_web_client(dirs: &ProductDirs, name: &str) -> Result<bool> {
    validate_name(name)?;
    let manifest: Value = serde_json::from_slice(&std::fs::read(
        profile(dirs)
            .join("node_modules")
            .join(name)
            .join("package.json"),
    )?)?;
    Ok(manifest
        .pointer("/dsh/client/platform")
        .and_then(Value::as_str)
        == Some("web"))
}

pub fn content_hash(dirs: &ProductDirs, name: &str) -> Result<String> {
    hash_with(dirs, name, None)
}

fn hash_with(
    dirs: &ProductDirs,
    name: &str,
    observe: Option<&mut dyn FnMut(&Path, &[u8])>,
) -> Result<String> {
    validate_name(name)?;
    let root = profile(dirs);
    let modules = root
        .join("node_modules")
        .canonicalize()
        .context(t(Msg::CapDshProfileNoInstalledPackages))?;
    let package = modules
        .join(name)
        .canonicalize()
        .context(t(Msg::CapDshBundleNotInstalled))?;
    let manifest: Value = serde_json::from_slice(&std::fs::read(package.join("package.json"))?)?;
    ensure!(
        manifest["name"] == name && manifest["dsh"]["bundle"].is_object(),
        t(Msg::CapInstalledPackageNotRequestedDshBundle)
    );
    let mut graph = BTreeMap::new();
    collect(&modules, &package, &mut graph, observe)?;
    let mut hash = Sha256::new();
    // The graph contains resolved dependency edges and their installed bytes.
    // Unrelated lockfile entries do not change what this package will load.
    hash.update(b"atomcode-dsh-bundle-v2\0");
    match std::fs::read(root.join("cordis.patch.yml")) {
        Ok(bytes) => {
            hash.update(b"profile-patch\0");
            hash.update(Sha256::digest(bytes));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    hash.update(serde_json::to_vec(&(
        name,
        package.strip_prefix(&modules)?,
        graph,
    ))?);
    Ok(format!("{:x}", hash.finalize()))
}

/// Read a sidecar-advertised browser entry. Bind both the manifest that selects
/// the export and the exact bytes returned to the same approved package hash.
pub fn web_client_source(dirs: &ProductDirs, name: &str) -> Result<String> {
    web_client_with_digest(dirs, name).map(|(source, _)| source)
}

pub fn web_client_with_digest(dirs: &ProductDirs, name: &str) -> Result<(String, String)> {
    validate_name(name)?;
    let _lease = lock_for_activation(dirs)?;
    let root = profile(dirs);
    let selection: Value = serde_json::from_slice(&std::fs::read(root.join("package.json"))?)?;
    ensure!(
        selection
            .pointer("/dsh/profile/bundles")
            .and_then(Value::as_array)
            .is_some_and(|names| names.iter().any(|n| n.as_str() == Some(name))),
        t(Msg::CapBundleNotSelected)
    );
    let modules = root.join("node_modules").canonicalize()?;
    let package = modules.join(name).canonicalize()?;
    ensure!(
        package.starts_with(&modules),
        t(Msg::CapBundleEscapesProfile)
    );
    let manifest_bytes = std::fs::read(package.join("package.json"))?;
    let manifest: Value = serde_json::from_slice(&manifest_bytes)?;
    ensure!(
        manifest["name"] == name
            && manifest
                .pointer("/dsh/client/platform")
                .and_then(Value::as_str)
                == Some("web"),
        t(Msg::CapBundleNoWebClient)
    );
    let export = &manifest["exports"]["./client"];
    let path = export
        .as_str()
        .or_else(|| export["default"].as_str())
        .context(t(Msg::CapMissingClientExport))?;
    let relative = Path::new(
        path.strip_prefix("./")
            .context(t(Msg::CapExpectedPackageLocalClientExport))?,
    );
    ensure!(
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        t(Msg::CapInvalidClientExportPath)
    );
    let source = package.join(relative).canonicalize()?;
    ensure!(
        source.starts_with(&package) && source.is_file(),
        t(Msg::CapClientExportEscapesBundle)
    );
    let bytes = std::fs::read(source)?;
    let mut manifest_ok = false;
    let mut source_ok = false;
    let expected_manifest = Sha256::digest(&manifest_bytes);
    let expected_source = Sha256::digest(&bytes);
    let hash = hash_with(
        dirs,
        name,
        Some(&mut |entry, digest| {
            if entry == Path::new("package.json") {
                manifest_ok = digest == &expected_manifest[..];
            }
            if entry == relative {
                source_ok = digest == &expected_source[..];
            }
        }),
    )?;
    ensure!(
        manifest_ok
            && source_ok
            && hook_trust::is_trusted(
                &hook_trust::load_trust(dirs.user()),
                &format!("dsh:{name}"),
                &hash
            ),
        t(Msg::CapWebClientNoCurrentContentApproval)
    );
    Ok((String::from_utf8(bytes)?, hash))
}

fn profile_names(dirs: &ProductDirs) -> Result<Vec<String>> {
    let manifest = match std::fs::read(profile(dirs).join("package.json")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let manifest: Value = serde_json::from_slice(&manifest)?;
    let Some(names) = manifest.pointer("/dsh/profile/bundles") else {
        return Ok(Vec::new());
    };
    serde_json::from_value(names.clone()).context(t(Msg::CapInvalidDshProfileBundleList))
}

/// Package identifiers that may be shown without importing code or evaluating trust.
/// The profile can contain invalid entries; management reports those individually.
pub fn configured_packages(dirs: &ProductDirs) -> Result<Vec<String>> {
    Ok(profile_names(dirs)?
        .into_iter()
        .filter(|name| validate_name(name).is_ok())
        .collect())
}

/// Selected bundle names in DSH profile order and their current trust decisions.
/// Unreadable package contents never inherit an earlier approval.
pub fn selected(dirs: &ProductDirs) -> Result<Vec<(String, Result<bool>)>> {
    Ok(selected_digests(dirs)?
        .into_iter()
        .map(|(name, decision)| (name, decision.map(|digest| digest.is_some())))
        .collect())
}

pub fn selected_digests(dirs: &ProductDirs) -> Result<Vec<(String, Result<Option<String>>)>> {
    Ok(bundle_digests(dirs)?
        .into_iter()
        .map(|(name, result)| {
            (
                name,
                result.map(|bundle| bundle.trusted.then_some(bundle.digest)),
            )
        })
        .collect())
}

/// The inventory can show an untrusted digest, but activation must only use selected_digests.
pub struct BundleDigest {
    pub digest: String,
    pub trusted: bool,
}

pub fn bundle_digests(dirs: &ProductDirs) -> Result<Vec<(String, Result<BundleDigest>)>> {
    let names = profile_names(dirs)?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let grants = hook_trust::load_trust(dirs.user());
    Ok(names
        .into_iter()
        .map(|name| {
            let decision = content_hash(dirs, &name).map(|digest| BundleDigest {
                trusted: hook_trust::is_trusted(&grants, &format!("dsh:{name}"), &digest),
                digest,
            });
            (name, decision)
        })
        .collect())
}

pub fn trust(dirs: &ProductDirs, name: &str) -> Result<String> {
    trust_version(dirs, name, None)
}

/// A queued approval must still refer to the contents the user reviewed.
pub fn trust_for_digest(dirs: &ProductDirs, name: &str, expected: &str) -> Result<String> {
    trust_version(dirs, name, Some(expected))
}

fn trust_version(dirs: &ProductDirs, name: &str, expected: Option<&str>) -> Result<String> {
    let _lease = lock_for_change(dirs)?;
    let digest = content_hash(dirs, name)?;
    ensure!(
        expected.is_none_or(|expected| expected == digest),
        t(Msg::CapInstalledPackageChangedRefreshPluginList)
    );
    hook_trust::trust(dirs.user(), &format!("dsh:{name}"), &digest)?;
    Ok(digest)
}

/// One durable requirement per row and policy role. Concurrent runtime starts
/// only add independent records; a disappearing sidecar never erases one.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
pub struct RequiredPolicy {
    pub package: String,
    pub row: String,
    pub role: String,
}

pub fn policy_dir(dirs: &ProductDirs) -> PathBuf {
    dirs.user().join("dsh/required-policies")
}

fn policy_package_dir(dirs: &ProductDirs, name: &str) -> PathBuf {
    policy_dir(dirs).join(format!("{:x}", Sha256::digest(name.as_bytes())))
}

pub fn remember_policy(dirs: &ProductDirs, policy: &RequiredPolicy) -> Result<()> {
    validate_name(&policy.package)?;
    ensure!(
        matches!(policy.role.as_str(), "pre" | "execute" | "post" | "step"),
        t(Msg::CapUnsupportedDshPolicyRole)
    );
    let bytes = serde_json::to_vec(policy)?;
    let path = policy_package_dir(dirs, &policy.package)
        .join(format!("{:x}.json", Sha256::digest(&bytes)));
    crate::fs::atomic_write(&path, &bytes, 0o600)
}

pub fn required_policies(dirs: &ProductDirs) -> Result<BTreeSet<RequiredPolicy>> {
    let packages = match std::fs::read_dir(policy_dir(dirs)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(e.into()),
    };
    let mut policies = BTreeSet::new();
    for package in packages {
        for record in std::fs::read_dir(package?.path())? {
            let path = record?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                let policy: RequiredPolicy = serde_json::from_slice(&std::fs::read(path)?)?;
                // Older P1 builds recorded a capability they never executed. Keep
                // those files for older readers; P1 rejects the bundle at admission.
                if policy.role != "step-admission" {
                    policies.insert(policy);
                }
            }
        }
    }
    Ok(policies)
}

/// A model grant is separate from Node execution trust and covers one installed digest.
pub fn set_model_access(dirs: &ProductDirs, name: &str, allow: bool) -> Result<()> {
    change_model_access(dirs, name, allow, None)
}

pub fn allow_model_for_digest(dirs: &ProductDirs, name: &str, digest: &str) -> Result<()> {
    change_model_access(dirs, name, true, Some(digest))
}

fn change_model_access(
    dirs: &ProductDirs,
    name: &str,
    allow: bool,
    expected: Option<&str>,
) -> Result<()> {
    validate_name(name)?;
    let _lease = lock_for_change(dirs)?;
    let key = format!("dsh-model:{name}");
    if !allow {
        return hook_trust::untrust(dirs.user(), &key);
    }
    let digest = content_hash(dirs, name)?;
    ensure!(
        expected.is_none_or(|expected| expected == digest),
        t(Msg::CapInstalledPackageChangedRefreshPluginList)
    );
    ensure!(
        hook_trust::is_trusted(
            &hook_trust::load_trust(dirs.user()),
            &format!("dsh:{name}"),
            &digest
        ),
        t(Msg::CapTrustInstalledDshPackageBeforeAllowing)
    );
    hook_trust::trust(dirs.user(), &key, &digest)
}

pub fn untrust(dirs: &ProductDirs, name: &str) -> Result<()> {
    let _lease = lock_for_change(dirs)?;
    revoke(dirs, name)
}

fn revoke(dirs: &ProductDirs, name: &str) -> Result<()> {
    validate_name(name)?;
    hook_trust::untrust(dirs.user(), &format!("dsh-model:{name}"))?;
    hook_trust::untrust(dirs.user(), &format!("dsh:{name}"))?;
    match std::fs::remove_dir_all(policy_package_dir(dirs, name)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Run the pinned standalone package manager and collect output for either driver.
pub fn manage(dirs: &ProductDirs, operation: &str, spec: &str) -> Result<String> {
    run_manager(dirs, operation, spec, &[], None)
}

pub fn install(dirs: &ProductDirs, spec: &str, approved_builds: &[String]) -> Result<String> {
    install_from(dirs, spec, approved_builds, None)
}

pub fn install_from(
    dirs: &ProductDirs,
    spec: &str,
    approved_builds: &[String],
    registry: Option<&str>,
) -> Result<String> {
    run_manager(dirs, "install", spec, approved_builds, registry)
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct MarketTarget {
    pub name: String,
    pub version: String,
    pub spec: String,
    pub registry: Option<String>,
}

pub fn market_targets(dirs: &ProductDirs, url: &str) -> Result<Vec<MarketTarget>> {
    Ok(serde_json::from_str(&manage(dirs, "targets", url)?)?)
}

fn run_manager(
    dirs: &ProductDirs,
    operation: &str,
    spec: &str,
    approved_builds: &[String],
    registry: Option<&str>,
) -> Result<String> {
    let manager = if matches!(operation, "install" | "uninstall" | "index" | "targets") {
        super::dsh_distribution::ensure_installed(dirs)?
    } else {
        runtime_lib(dirs).join("manage.mjs")
    };
    anyhow::ensure!(
        manager.is_file(),
        t(Msg::CapDshPackageManagerMissing {
            manager: &manager.display().to_string()
        })
    );
    let _lease = matches!(operation, "install" | "uninstall")
        .then(|| lock_for_change(dirs))
        .transpose()?;
    let mut command = std::process::Command::new("node");
    command.env_clear().envs(package_env());
    if let Some(registry) = registry {
        command.env("ATOMCODE_DSH_SELECTED_REGISTRY", registry);
    }
    let output = command
        .arg(manager)
        .arg(operation)
        .arg(profile(dirs))
        .arg(spec)
        .args(approved_builds)
        .output()
        .context(t(Msg::CapStartDshPackageManagerNodeNewer))?;
    anyhow::ensure!(
        output.status.success(),
        t(Msg::CapDshFailed {
            operation: &operation.to_string(),
            status: &output.status.to_string(),
            stderr: &String::from_utf8_lossy(&output.stderr).trim().to_string()
        })
    );
    if operation == "uninstall" {
        revoke(dirs, spec.trim())?;
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Environment for the processes that install or run DSH package code: the
/// caller's, minus anything that would hand a package the user's credentials.
/// Credential-shaped names follow the rule the upstream package manager already
/// applies to pnpm (KEY, PASSWORD, SECRET, TOKEN), widened to agent sockets and
/// askpass helpers. The host's own `ATOMCODE_*` settings are not the package's
/// business either; anything a child needs from them is set explicitly after.
/// Node's permission mode limits files, not `process.env`, so this is the only
/// barrier between a trusted package and an exported API key.
pub fn package_env() -> impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)> {
    std::env::vars_os().filter(|(name, _)| !withheld_from_packages(name))
}

fn withheld_from_packages(name: &std::ffi::OsStr) -> bool {
    // Windows names are case-insensitive, so `api_key` and `API_KEY` are one variable.
    let name = name.to_string_lossy().to_ascii_uppercase();
    name.starts_with("ATOMCODE_")
        || [
            "KEY",
            "PASSWORD",
            "SECRET",
            "TOKEN",
            "CREDENTIAL",
            "ASKPASS",
            "AUTH_SOCK",
        ]
        .iter()
        .any(|word| name.contains(word))
}

#[cfg(test)]
mod tests {
    #[test]
    fn packages_do_not_inherit_credentials_or_host_settings() {
        for name in [
            "OPENAI_API_KEY",
            "anthropic_auth_token",
            "GITHUB_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "PGPASSWORD",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "SSH_AUTH_SOCK",
            "GIT_ASKPASS",
            "ATOMCODE_ASKPASS_SOCK",
            "ATOMCODE_HOME",
        ] {
            assert!(super::withheld_from_packages(name.as_ref()), "{name}");
        }
        for name in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "SystemRoot",
            "TMPDIR",
            "LANG",
            "HTTPS_PROXY",
            "no_proxy",
            "NODE_EXTRA_CA_CERTS",
            "XDG_DATA_HOME",
            "DSH_HOME",
        ] {
            assert!(!super::withheld_from_packages(name.as_ref()), "{name}");
        }
    }

    use super::*;

    #[test]
    fn describing_configured_packages_reads_only_valid_names_from_the_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(temp.path(), ".test");
        assert!(configured_packages(&dirs).unwrap().is_empty());
        let root = profile(&dirs);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("package.json"), r#"{"dsh":{"profile":{"bundles":["@scope/first","some invalid text","second"],"private":"fixture-value"}}}"#).unwrap();
        assert_eq!(
            configured_packages(&dirs).unwrap(),
            ["@scope/first", "second"]
        );
        // Management can still diagnose each invalid or missing installation.
        let decisions = selected(&dirs).unwrap();
        assert_eq!(decisions.len(), 3);
        assert!(decisions.iter().all(|(_, trust)| trust.is_err()));
    }

    #[test]
    fn web_client_requires_current_selection_and_approval_for_its_exact_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(temp.path(), ".test");
        let root = profile(&dirs);
        let bundle = root.join("node_modules/example");
        std::fs::create_dir_all(&bundle).unwrap();
        let manifest = r#"{"name":"example","dsh":{"client":{"platform":"web"},"bundle":{}},"exports":{"./client":{"default":"./client.js"}}}"#;
        let selection = r#"{"dsh":{"profile":{"bundles":["example"]}}}"#;
        let write_manifest =
            |value: &str| std::fs::write(bundle.join("package.json"), value).unwrap();
        let source = || web_client_source(&dirs, "example");
        std::fs::write(root.join("package.json"), selection).unwrap();
        write_manifest(manifest);
        std::fs::write(bundle.join("client.js"), "approved").unwrap();
        assert!(source().is_err());
        trust(&dirs, "example").unwrap();
        assert_eq!(source().unwrap(), "approved");
        std::fs::write(bundle.join("client.js"), "changed").unwrap();
        assert!(source().is_err());
        std::fs::write(bundle.join("client.js"), "approved").unwrap();
        std::fs::write(root.join("package.json"), "{}").unwrap();
        assert!(source().is_err());
        std::fs::write(root.join("package.json"), selection).unwrap();
        write_manifest(&manifest.replace("./client.js", "./../client.js"));
        trust(&dirs, "example").unwrap();
        assert!(source().is_err());
        write_manifest(manifest);
        trust(&dirs, "example").unwrap();
        untrust(&dirs, "example").unwrap();
        assert!(source().is_err());
    }

    #[test]
    fn dsh_activation_excludes_profile_changes_until_import_finishes() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(temp.path(), ".test");
        let activation = lock_for_activation(&dirs).unwrap();
        assert!(lock_for_activation(&dirs).is_ok());
        std::thread::scope(|scope| {
            let (done, result) = std::sync::mpsc::channel();
            let dirs = &dirs;
            scope.spawn(move || done.send(untrust(dirs, "example")).unwrap());
            assert!(matches!(
                result.recv_timeout(std::time::Duration::from_millis(100)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
            assert_eq!(profile_revision(dirs).unwrap(), 0);
            assert!(lock_for_activation(dirs).is_err());
            drop(activation);
            result
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
        });
        let change = lock_for_change(&dirs).unwrap();
        assert!(lock_for_activation(&dirs).is_err());
        drop(change);
        untrust(&dirs, "example").unwrap();
    }

    #[test]
    fn dsh_grant_tracks_dependency_bytes_and_can_be_revoked_after_removal() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(temp.path(), ".test");
        let root = profile(&dirs);
        let modules = root.join("node_modules");
        let bundle = modules.join("@probe/tool");
        let helper = modules.join("helper");
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::create_dir_all(&helper).unwrap();
        std::fs::write(root.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'").unwrap();
        std::fs::write(bundle.join("package.json"), r#"{"name":"@probe/tool","dsh":{"bundle":{"patch":"./patch.yml"}},"dependencies":{"helper":"1"}}"#).unwrap();
        std::fs::write(
            helper.join("package.json"),
            r#"{"name":"helper","version":"1"}"#,
        )
        .unwrap();
        std::fs::write(helper.join("index.js"), "export default 1").unwrap();
        let name = "@probe/tool";
        let id = "dsh:@probe/tool";
        assert!(set_model_access(&dirs, name, true)
            .unwrap_err()
            .to_string()
            .contains("Trust the installed"));
        let displayed = content_hash(&dirs, name).unwrap();
        let digest = trust_for_digest(&dirs, name, &displayed).unwrap();
        assert!(allow_model_for_digest(&dirs, name, "previously displayed digest").is_err());
        let model_key = format!("dsh-model:{name}");
        assert!(!hook_trust::load_trust(dirs.user()).contains_key(&model_key));
        allow_model_for_digest(&dirs, name, &digest).unwrap();
        assert!(hook_trust::is_trusted(
            &hook_trust::load_trust(dirs.user()),
            &model_key,
            &digest
        ));
        set_model_access(&dirs, name, false).unwrap();
        let grants = hook_trust::load_trust(dirs.user());
        assert!(!grants.contains_key(&model_key));
        assert!(hook_trust::is_trusted(&grants, id, &digest));
        std::fs::write(root.join("pnpm-lock.yaml"), "unrelated: changed").unwrap();
        assert_eq!(content_hash(&dirs, name).unwrap(), digest);
        let overlay = root.join("cordis.patch.yml");
        std::fs::write(&overlay, "- id: fixture\n  config: {count: 2}\n").unwrap();
        assert_ne!(content_hash(&dirs, name).unwrap(), digest);
        std::fs::remove_file(overlay).unwrap();
        assert_eq!(content_hash(&dirs, name).unwrap(), digest);
        std::fs::write(helper.join("index.js"), "export default 2").unwrap();
        assert!(!hook_trust::is_trusted(
            &grants,
            id,
            &content_hash(&dirs, name).unwrap()
        ));
        assert!(trust_for_digest(&dirs, name, &displayed).is_err());
        assert!(!hook_trust::is_trusted(
            &hook_trust::load_trust(dirs.user()),
            id,
            &content_hash(&dirs, name).unwrap()
        ));
        assert!(trust(&dirs, "../@probe/tool").is_err());
        let policy = RequiredPolicy {
            package: name.to_owned(),
            row: "guard".to_owned(),
            role: "pre".to_owned(),
        };
        remember_policy(&dirs, &policy).unwrap();
        assert!(required_policies(&dirs).unwrap().contains(&policy));
        std::fs::remove_dir_all(bundle).unwrap();
        untrust(&dirs, name).unwrap();
        assert!(required_policies(&dirs).unwrap().is_empty());
        assert!(!hook_trust::load_trust(dirs.user()).contains_key(id));
    }
}
