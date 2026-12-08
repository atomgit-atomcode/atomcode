//! Checkout labels for terminal display.
use atomcode_capabilities::workspace_vcs::JujutsuWorkspace;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use std::time::{Duration, Instant};

pub(crate) fn current(cwd: &str) -> Option<String> {
    worktree_branch(cwd).map(|(_, branch)| branch)
}

type WorktreeBranch = (PathBuf, String);
type CacheEntry = (String, Instant, Option<WorktreeBranch>);
static CACHE: Mutex<Option<CacheEntry>> = Mutex::new(None);
static JJ_PROBE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

pub(crate) fn worktree_branch(cwd: &str) -> Option<WorktreeBranch> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if let Some((path, at, branch)) = cache.as_ref() {
        if path == cwd && now.duration_since(*at) < Duration::from_secs(2) {
            return branch.clone();
        }
    }
    let expanded = crate::text::expand_home_with(cwd, crate::text::home_dir().as_deref());
    let path = Path::new(&expanded);
    let Some(workspace) = JujutsuWorkspace::discover(path) else {
        let branch = atomcode_capabilities::git_branch::worktree_branch(path);
        *cache = Some((cwd.into(), now, branch.clone()));
        return branch;
    };

    // Keep the previous label for this workspace while a background read refreshes it.
    let label = cache
        .as_ref()
        .filter(|(path, _, _)| path == cwd)
        .and_then(|(_, _, branch)| branch.as_ref())
        .filter(|(root, label)| {
            *root == workspace.root && (label == "jj" || label.starts_with("jj "))
        })
        .cloned()
        .unwrap_or_else(|| (workspace.root.clone(), "jj".into()));
    *cache = Some((cwd.into(), now, Some(label.clone())));
    drop(cache);

    if JJ_PROBE_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return Some(label);
    }
    let cwd = cwd.to_owned();
    let probe = std::thread::Builder::new()
        .name("jj-display".into())
        .spawn(move || {
            let label = workspace.recorded_change().map_or_else(
                || "jj".to_owned(),
                |change| format!("jj {}", change.label()),
            );
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if cache
                .as_ref()
                .is_some_and(|(path, at, _)| path == &cwd && *at == now)
            {
                *cache = Some((cwd, now, Some((workspace.root, label))));
            }
            JJ_PROBE_IN_FLIGHT.store(false, Ordering::Release);
        });
    if probe.is_err() {
        JJ_PROBE_IN_FLIGHT.store(false, Ordering::Release);
    }
    Some(label)
}
