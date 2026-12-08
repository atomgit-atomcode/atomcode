//! Checkout labels for terminal display.
use atomcode_capabilities::workspace_vcs::JujutsuWorkspace;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const DISCOVERY_INTERVAL: Duration = Duration::from_secs(2);
const JJ_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const CACHE_RETENTION: Duration = Duration::from_secs(60);

type WorktreeBranch = (PathBuf, String);

enum Checkout {
    Git(Option<WorktreeBranch>),
    Jujutsu(JujutsuWorkspace),
}

#[derive(Default)]
struct JjLabels {
    entries: HashMap<PathBuf, (Instant, String)>,
    in_flight: bool,
}

impl JjLabels {
    /// Return the current label and whether this caller owns the next refresh.
    fn lookup(&mut self, root: &Path, now: Instant) -> (String, bool) {
        let entry = self.entries.get(root);
        let label = entry.map_or_else(|| "jj".to_owned(), |(_, label)| label.clone());
        let due = entry.is_none_or(|(at, _)| now.duration_since(*at) >= JJ_REFRESH_INTERVAL);
        let refresh = due && !self.in_flight;
        if refresh {
            self.in_flight = true;
        }
        (label, refresh)
    }

    fn complete(&mut self, root: PathBuf, label: String, now: Instant) {
        self.entries
            .retain(|_, (at, _)| now.duration_since(*at) < CACHE_RETENTION);
        self.entries.insert(root, (now, label));
        self.in_flight = false;
    }
}

#[derive(Default)]
struct CheckoutCache {
    directories: HashMap<String, (Instant, Checkout)>,
    jj: JjLabels,
}

static CACHE: LazyLock<Mutex<CheckoutCache>> = LazyLock::new(Mutex::default);

pub(crate) fn current(cwd: &str) -> Option<String> {
    worktree_branch(cwd).map(|(_, branch)| branch)
}

pub(crate) fn worktree_branch(cwd: &str) -> Option<WorktreeBranch> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    cache
        .directories
        .retain(|_, (at, _)| now.duration_since(*at) < DISCOVERY_INTERVAL);
    let (_, checkout) = cache.directories.entry(cwd.to_owned()).or_insert_with(|| {
        let expanded = crate::text::expand_home_with(cwd, crate::text::home_dir().as_deref());
        let path = Path::new(&expanded);
        let checkout = match JujutsuWorkspace::discover(path) {
            Some(workspace) => Checkout::Jujutsu(workspace),
            None => Checkout::Git(atomcode_capabilities::git_branch::worktree_branch(path)),
        };
        (now, checkout)
    });

    let workspace = match checkout {
        Checkout::Git(branch) => return branch.clone(),
        Checkout::Jujutsu(workspace) => workspace.clone(),
    };
    let (label, refresh) = cache.jj.lookup(&workspace.root, now);
    let branch = Some((workspace.root.clone(), label.clone()));
    drop(cache);

    if refresh {
        refresh_jj_label(workspace, label);
    }
    branch
}

fn refresh_jj_label(workspace: JujutsuWorkspace, previous_label: String) {
    let root = workspace.root.clone();
    let probe = std::thread::Builder::new()
        .name("jj-display".into())
        .spawn(move || {
            let label = workspace.recorded_change().map_or_else(
                || "jj".to_owned(),
                |change| format!("jj {}", change.label()),
            );
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache.jj.complete(workspace.root, label, Instant::now());
        });
    if probe.is_err() {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.jj.complete(root, previous_label, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_jj_workspaces_keep_their_labels_and_refresh_independently() {
        let mut labels = JjLabels::default();
        let first = Path::new("first");
        let second = Path::new("second");
        let now = Instant::now();

        assert_eq!(labels.lookup(first, now), ("jj".into(), true));
        assert_eq!(labels.lookup(second, now), ("jj".into(), false));
        assert_eq!(labels.lookup(first, now), ("jj".into(), false));

        labels.complete(first.into(), "jj feature".into(), now);
        assert_eq!(labels.lookup(second, now), ("jj".into(), true));
        labels.complete(second.into(), "jj change".into(), now);

        for (root, label) in [(first, "jj feature"), (second, "jj change")] {
            assert_eq!(
                labels.lookup(root, now + Duration::from_secs(2)),
                (label.into(), false)
            );
        }

        let later = now + JJ_REFRESH_INTERVAL;
        assert_eq!(labels.lookup(first, later), ("jj feature".into(), true));
        assert_eq!(labels.lookup(second, later), ("jj change".into(), false));
    }
}
