//! Durable KV medium for DSH domains. Each mutation merges under an OS lock;
//! sidecars and independent AtomCode processes never replace a stale snapshot.
use std::{collections::BTreeMap, fs, io::ErrorKind};

use anyhow::{ensure, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    name: String,
    tables: Vec<String>,
    version: u64,
    has_global: bool,
    #[serde(default)]
    compatible_versions: Vec<u64>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Operation {
    Load,
    Put {
        table: String,
        key: String,
        value: Value,
    },
    Delete {
        table: String,
        keys: Vec<String>,
    },
    Global {
        value: Value,
    },
}

#[derive(Serialize, Deserialize)]
struct Document {
    version: u64,
    tables: BTreeMap<String, BTreeMap<String, Value>>,
    global: Value,
}

fn valid_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

fn failure(code: &str, message: impl std::fmt::Display) -> Value {
    json!({"error":{"code":code,"message":message.to_string()}})
}

pub async fn domain_storage(
    dirs: &crate::ProductDirs,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value> {
    let descriptor: Descriptor = serde_json::from_value(params["descriptor"].clone())?;
    let op: Operation = serde_json::from_value(params)?;
    ensure!(
        valid_name(&descriptor.name) && descriptor.tables.iter().all(|n| valid_name(n)),
        "invalid storage descriptor"
    );
    let root = dirs.user().join("dsh/storage");
    tokio::task::spawn_blocking(move || apply(&root, descriptor, op, cancel))
        .await
        .context("DSH storage worker")?
}

fn apply(
    root: &std::path::Path,
    descriptor: Descriptor,
    op: Operation,
    cancel: CancellationToken,
) -> Result<Value> {
    fs::create_dir_all(root)?;
    let base = root.join(format!("unit-{}", descriptor.name));
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(base.with_extension("lock"))?;
    loop {
        ensure!(!cancel.is_cancelled(), "storage request cancelled");
        match FileExt::try_lock_exclusive(&lock) {
            Ok(()) => break,
            Err(err) if err.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            Err(err) => return Err(err.into()),
        }
    }
    ensure!(!cancel.is_cancelled(), "storage request cancelled");
    let path = base.with_extension("json");
    let mut document: Document = match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(doc) => doc,
            Err(err) => return Ok(failure("malformed-medium", err)),
        },
        Err(err) if err.kind() == ErrorKind::NotFound => Document {
            version: descriptor.version,
            tables: BTreeMap::new(),
            global: Value::Null,
        },
        Err(err) => return Err(err.into()),
    };
    if document.version != descriptor.version
        && !descriptor.compatible_versions.contains(&document.version)
    {
        return Ok(failure(
            "version-mismatch",
            format!(
                "domain {} stored at version {}, requested {}",
                descriptor.name, document.version, descriptor.version
            ),
        ));
    }
    let declared = |table: &String| descriptor.tables.contains(table);
    match op {
        Operation::Load => {
            document.tables.retain(|table, _| declared(table));
            for table in &descriptor.tables {
                document.tables.entry(table.clone()).or_default();
            }
            return Ok(
                json!({"value":{"tables":document.tables,"global":if descriptor.has_global {document.global} else {Value::Null}}}),
            );
        }
        Operation::Put { table, key, value } => {
            ensure!(declared(&table), "undeclared table");
            document.tables.entry(table).or_default().insert(key, value);
        }
        Operation::Delete { table, keys } => {
            ensure!(declared(&table), "undeclared table");
            let changed = document.tables.get_mut(&table).is_some_and(|records| {
                let before = records.len();
                for key in keys {
                    records.remove(&key);
                }
                before != records.len()
            });
            if !changed {
                return Ok(Value::Null);
            }
        }
        Operation::Global { value } => {
            ensure!(descriptor.has_global, "no global slot");
            document.global = value;
        }
    }
    document.version = descriptor.version;
    let bytes = serde_json::to_vec(&document)?;
    match crate::fs::atomic_write(&path, &bytes, 0o600) {
        Ok(()) => Ok(Value::Null),
        Err(err) => Ok(failure("unknown-state", err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_domain_commits_keep_unrelated_records() {
        let root = tempfile::tempdir().unwrap();
        let dirs = crate::ProductDirs::new(root.path(), "project");
        let descriptor = json!({"name":"shared","version":1,"tables":["visits"],"hasGlobal":false});
        let mut writes = tokio::task::JoinSet::new();
        for index in 0..32 {
            let dirs = dirs.clone();
            let put = json!({"descriptor":descriptor,"op":"put","table":"visits","key":index.to_string(),"value":index});
            writes.spawn(async move { domain_storage(&dirs, put, CancellationToken::new()).await });
        }
        while let Some(result) = writes.join_next().await {
            assert_eq!(result.unwrap().unwrap(), Value::Null);
        }
        let result = domain_storage(
            &dirs,
            json!({"descriptor":descriptor,"op":"load"}),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let visits = result["value"]["tables"]["visits"].as_object().unwrap();
        assert_eq!(visits.len(), 32);
        for index in 0..32 {
            assert_eq!(visits[&index.to_string()], index);
        }
    }
}
