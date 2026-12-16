//! First-use installation of the product-pinned DSH runtime.
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, process::Command};

use super::dsh_trust::{profile_lock_file, runtime_lib};
use crate::ProductDirs;

pub(super) const PIN: &str = include_str!("../../../../integrations/dsh/runtime-tar.sha256");
/// Upstream DSH version the pinned payload was built from.
pub(super) const UPSTREAM: &str = include_str!("../../../../integrations/dsh/runtime-version");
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
    let url = runtime_url(atomcode_config::endpoints::dsh_runtime_download_base());
    let response = Command::new("node")
        .args(["--input-type=module", "-e", FETCH, "--", &url])
        .output()
        .context("fetch the pinned DSH runtime with Node 24.9 or newer")?;
    ensure!(
        response.status.success(),
        "DSH runtime installation failed: {} ({url})",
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

/// The runtime is published once per payload, not once per product release:
/// its address follows the pin, so every build carrying the same pin,
/// development builds included, downloads the same asset.
fn runtime_url(base: &str) -> String {
    format!(
        "{}/{}/dsh-runtime.tar.gz",
        base.trim_end_matches('/'),
        release_tag()
    )
}

/// `<upstream version>-<first 12 hex digits of the pin>`; the full pin is
/// still what the download is checked against.
fn release_tag() -> String {
    format!("{}-{}", UPSTREAM.trim(), &PIN.trim()[..12])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_is_addressed_by_its_pin_not_the_product_version() {
        let url = runtime_url("https://mirror.example/releases/download/");
        let pin = PIN.trim();
        assert_eq!(pin.len(), 64);
        assert_eq!(
            url,
            format!(
                "https://mirror.example/releases/download/{}-{}/dsh-runtime.tar.gz",
                UPSTREAM.trim(),
                &pin[..12]
            )
        );
        assert!(!url.contains(env!("CARGO_PKG_VERSION")));
    }
}
