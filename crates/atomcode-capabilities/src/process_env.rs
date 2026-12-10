//! Extra environment for child processes, kept out of the daemon's own.
//!
//! `std::env::set_var` is unsound in a multithreaded process: the daemon is
//! `axum` on a thread pool, so while one request writes the environment another
//! thread may be reading it — `Command::spawn` reads it to build the child's
//! environment. The value that needs setting also changes at runtime: a data
//! package installed later points `ZIG_LIB_DIR` at its own `lib/`.
//!
//! So the value lives in a registry here, and is applied to each child at
//! spawn time instead of being written into the process. The daemon populates
//! it (it knows what a package declared); the tool layer applies it (it is the
//! only place that spawns shells), so neither has to know the other.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::{OnceLock, RwLock};

/// The most variables the registry may hold.
///
/// The registry is a process-wide side channel, and anything that can write to
/// it can make every child process carry the value. A bound keeps a mistake
/// (a key built from user input, a loop that never ends) from turning into an
/// unbounded map. The real use is a handful of fixed names — `ZIG_LIB_DIR`
/// today — so this is far above what is needed.
const MAX_KEYS: usize = 64;

fn table() -> &'static RwLock<BTreeMap<String, OsString>> {
    static TABLE: OnceLock<RwLock<BTreeMap<String, OsString>>> = OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Set (or replace) a variable every child process receives.
///
/// A new key is refused once the registry holds [`MAX_KEYS`] of them; replacing
/// an existing key always works.
pub fn set(key: impl Into<String>, value: impl Into<OsString>) {
    let key = key.into();
    if let Ok(mut map) = table().write() {
        if !map.contains_key(&key) && map.len() >= MAX_KEYS {
            // `tracing` is an optional dependency of this crate, and this
            // module is compiled without any feature, so the refusal is
            // reported on stderr instead.
            eprintln!(
                "atomcode: not registering {key}: the child-process environment already holds {MAX_KEYS} variables"
            );
            return;
        }
        map.insert(key, value.into());
    }
}

/// Drop a variable, so children started afterwards no longer inherit it.
pub fn remove(key: &str) {
    if let Ok(mut map) = table().write() {
        map.remove(key);
    }
}

/// The value registered for a key, if any.
pub fn get(key: &str) -> Option<OsString> {
    table().read().ok().and_then(|map| map.get(key).cloned())
}

/// Apply the registry to a `tokio` child command.
pub fn apply_async(cmd: &mut tokio::process::Command) {
    let Ok(map) = table().read() else {
        return;
    };
    for (key, value) in map.iter() {
        cmd.env(key, value);
    }
}

/// Apply the registry to a std `Command` — the sibling of [`apply_async`] for
/// the spawners outside the tool layer (package probes, the transcription
/// engine). Same values, same spawn-time semantics: the daemon's own
/// environment is never written.
pub fn apply_sync(cmd: &mut std::process::Command) {
    let Ok(map) = table().read() else {
        return;
    };
    for (key, value) in map.iter() {
        cmd.env(key, value);
    }
}
