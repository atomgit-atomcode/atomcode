//! Attribute only the display diff. The two pinned trees and the complete
//! rewind ledger must still describe everything on disk, including Git imports.
use super::{git_command, validate_object_id, CaptureBudget, WorkspaceCheckpoint};
use std::collections::BTreeSet;

impl WorkspaceCheckpoint {
    fn repository_output(&self, args: &[&str], budget: &CaptureBudget<'_>) -> Option<Vec<u8>> {
        let mut command = git_command();
        command
            .current_dir(&self.worktree)
            .env("GIT_NO_LAZY_FETCH", "1")
            .args(["--no-optional-locks", "--no-replace-objects"])
            .args(args);
        let output = self.git_output(command, None, Some(budget)).ok()?;
        output.status.success().then_some(output.stdout)
    }

    pub(in crate::session) fn turn_head(&self, budget: &CaptureBudget<'_>) -> Option<String> {
        let bytes = self.repository_output(&["rev-parse", "--verify", "HEAD"], budget)?;
        let id = std::str::from_utf8(&bytes).ok()?.trim();
        validate_object_id(id).ok()?;
        Some(id.to_owned())
    }

    // Never infer authorship just because HEAD moved. Require a completed
    // integration in this worktree's HEAD reflog, and identical paths, modes,
    // and before/after blob IDs in both diffs. A local edit on either side of
    // an imported file therefore keeps the file visible.
    pub(in crate::session) fn imported_paths(
        &self,
        head: &str,
        before: &str,
        after: &str,
        budget: &CaptureBudget<'_>,
    ) -> Option<BTreeSet<String>> {
        let log = self.repository_output(
            &["reflog", "show", "-64", "--format=%H%x09%gs", "HEAD"],
            budget,
        )?;
        let log = String::from_utf8_lossy(&log);
        let spans = integrations(&log, head)?;
        if spans.is_empty() {
            return None;
        }
        let args = |a, b| {
            [
                "diff",
                "--raw",
                "--no-abbrev",
                "--no-renames",
                "-z",
                a,
                b,
                "--",
            ]
        };
        let shadow = self.run_git(args(before, after), None, Some(budget)).ok()?;
        let changes: std::collections::HashMap<_, _> = raw_changes(&shadow.stdout).collect();
        let mut imported = BTreeSet::new();
        for (from, to) in spans {
            let diff = self.repository_output(&args(from, to), budget)?;
            for (path, change) in raw_changes(&diff) {
                if changes.get(path) == Some(&change) {
                    imported.insert(std::str::from_utf8(path).ok()?.to_owned());
                }
            }
        }
        Some(imported)
    }
}

// Without rename detection each NUL-terminated header has exactly one path.
fn raw_changes(bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut parts = bytes.split(|&byte| byte == 0);
    std::iter::from_fn(move || {
        let header = parts.next()?;
        Some((parts.next()?, header))
    })
}

// Walk newest first. A rebase imports the change between the pre-rebase
// tip and the replayed tip, not between the old tip and the upstream base.
fn integrations<'a>(log: &'a str, head: &str) -> Option<Vec<(&'a str, &'a str)>> {
    let mut entries = Vec::new();
    for line in log.lines() {
        let (id, action) = line.split_once('\t')?;
        validate_object_id(id).ok()?;
        entries.push((id, action));
        if id == head {
            break;
        }
    }
    if entries.last()?.0 != head {
        return None;
    }
    let mut spans = Vec::new();
    let mut finish = None;
    for pair in entries.windows(2) {
        let (id, action) = pair[0];
        let previous = pair[1].0;
        // A pick's description is an arbitrary commit subject, which can
        // itself end in ": Fast-forward" or mention a rebase step.
        let Some((operation, description)) = action.split_once(": ") else {
            continue;
        };
        let pull = operation == "pull" || operation.starts_with("pull ");
        if !(pull || operation.starts_with("rebase ") || operation.starts_with("merge ")) {
            continue;
        }
        if operation.ends_with(" (finish)") {
            finish = Some(id);
        } else if operation.ends_with(" (continue)") || operation.ends_with(" (edit)") {
            // A manual conflict resolution or interactive edit can be local work.
            return None;
        } else if operation.ends_with(" (start)") {
            spans.push((previous, finish.take()?));
        } else if (pull || operation.starts_with("merge "))
            && (description == "Fast-forward" || description.starts_with("Merge made by "))
        {
            spans.push((previous, id));
        }
    }
    Some(spans)
}

#[cfg(test)]
mod tests {
    use super::integrations;

    #[test]
    fn replayed_commit_subjects_are_not_git_operations() {
        let log = concat!(
            "dddd\trebase (finish): returning to main\n",
            "dddd\trebase (pick): docs: Fast-forward\n",
            "cccc\trebase (start): checkout upstream\n",
            "bbbb\tcommit: local\n",
            "aaaa\tcommit: before",
        );
        assert_eq!(integrations(log, "aaaa"), Some(vec![("bbbb", "dddd")]));
    }

    #[test]
    fn missing_baseline_and_unfinished_rebases_never_hide_edits() {
        assert_eq!(integrations("aaaa\tcommit: only", "bbbb"), None);
        assert_eq!(
            integrations(
                "aaaa\trebase (start): checkout main\nbbbb\tcommit: before",
                "bbbb"
            ),
            None
        );
        assert_eq!(
            integrations(
                "aaaa\tcommit (amend): pull: Fast-forward\nbbbb\tcommit: before",
                "bbbb"
            ),
            Some(vec![])
        );
    }
}
