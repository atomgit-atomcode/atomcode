//! Run the pinned upstream KV suite against the production Rust medium.
#![cfg(all(unix, feature = "dsh", feature = "plugin"))]

use anyhow::{Context, Result};
use atomcode_capabilities::{dsh::domain_storage, ProductDirs};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

async fn serve(socket: UnixStream, root: std::path::PathBuf) -> Result<()> {
    let (reader, mut writer) = socket.into_split();
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = lines.next_line().await? {
        let message: Value = serde_json::from_str(&line)?;
        let id = message["id"].as_u64().context("missing fixture id")?;
        let dirs = ProductDirs::new(root.join(id.to_string()), "project");
        let reply =
            domain_storage(&dirs, message["params"].clone(), CancellationToken::new()).await?;
        writer.write_all(&serde_json::to_vec(&reply)?).await?;
        writer.write_all(b"\n").await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires DSH_SOURCE with the pinned upstream tree, dependencies and copied spike files; Node 24 on PATH"]
async fn upstream_storage_contract() -> Result<()> {
    let source = std::env::var("DSH_SOURCE")?;
    let root = tempfile::tempdir_in("/tmp")?;
    let path = root.path().join("kv.sock");
    let listener = UnixListener::bind(&path)?;
    let mut runner = tokio::process::Command::new("node")
        .current_dir(source)
        .env("DSH_STORAGE_SOCKET", path)
        .args([
            "node_modules/vitest/vitest.mjs",
            "run",
            "--config",
            "tmp/atomcode-spike/vitest.config.ts",
            "tmp/atomcode-spike/p3-storage.spec.ts",
        ])
        .kill_on_drop(true)
        .spawn()?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (socket, _) = accepted?;
                let root = root.path().to_owned();
                tokio::spawn(serve(socket, root));
            }
            status = runner.wait() => { anyhow::ensure!(status?.success(),"upstream KV suite failed"); return Ok(()); }
        }
    }
}
