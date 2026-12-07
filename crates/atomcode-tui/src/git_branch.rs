//! Read local symbolic HEAD without starting a process in the render loop.
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) fn current(cwd: &str) -> Option<String> {
    worktree_branch(cwd).map(|(_, branch)| branch)
}

type WorktreeBranch = (std::path::PathBuf, String);

pub(crate) fn worktree_branch(cwd: &str) -> Option<WorktreeBranch> {
    static CACHE: Mutex<Option<(String, Instant, Option<WorktreeBranch>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((path, at, branch)) = cache.as_ref() {
        if path == cwd && at.elapsed() < Duration::from_secs(1) {
            return branch.clone();
        }
    }
    let expanded = crate::text::expand_home_with(cwd, crate::text::home_dir().as_deref());
    let branch = atomcode_capabilities::git_branch::worktree_branch(Path::new(&expanded));
    *cache = Some((cwd.into(), Instant::now(), branch.clone()));
    branch
}
