//! First-use installation of the product-pinned DSH runtime.
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, process::Command};

use super::dsh_trust::{profile_lock_file, runtime_lib};
use crate::ProductDirs;

pub(super) const PIN: &str = include_str!("../../../../integrations/dsh/runtime-tar.sha256");
const FETCH: &str = include_str!("../../../../integrations/dsh/fetch-runtime.mjs");

pub(super) fn ensure_installed(dirs: &ProductDirs) -> Result<PathBuf> {
    let lib = runtime_lib(dirs);
    let manager = lib.join("manage.mjs");
    if manager.is_file() {
        return Ok(manager);
    }
    let lease = profile_lock_file(dirs, "runtime-install.lock")?;
    fs2::FileExt::lock_exclusive(&lease).context("lock DSH runtime installation")?;
    if manager.is_file() {
        return Ok(manager);
    }
    let target = lib.parent().context("missing DSH runtime directory")?;
    ensure!(
        !target.exists(),
        "Incomplete DSH runtime at {}",
        target.display()
    );
    let url = format!(
        "{}/v{}/dsh-runtime.tar.gz",
        atomcode_config::endpoints::update_download_base().trim_end_matches('/'),
        env!("CARGO_PKG_VERSION")
    );
    let response = Command::new("node")
        .args(["--input-type=module", "-e", FETCH, "--", &url])
        .output()
        .context("fetch the pinned DSH runtime with Node 24.9 or newer")?;
    ensure!(
        response.status.success(),
        "DSH runtime installation failed: {}",
        String::from_utf8_lossy(&response.stderr).trim()
    );
    ensure!(
        format!("{:x}", Sha256::digest(&response.stdout)) == PIN.trim(),
        "DSH runtime failed its pinned SHA-256 check"
    );
    let parent = target.parent().context("missing DSH installation root")?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(parent)?;
    tar::Archive::new(response.stdout.as_slice()).unpack(staging.path())?;
    fs::rename(staging.path(), target).context("publish verified DSH runtime")?;
    Ok(manager)
}
