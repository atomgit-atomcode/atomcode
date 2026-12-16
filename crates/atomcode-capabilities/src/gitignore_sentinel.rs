//! The one "drop a wildcard `.gitignore` here" helper for every machine-local
//! directory that must never reach version control.
//!
//! Three writers of this marker existed before this module: the memory store
//! (`memory/store.rs`, machine-local memory), the artifact store
//! (`tools/output_artifact.rs`, full tool outputs) and the session marker
//! (`session/manager.rs::write_project_marker`). The memory copy was a plain
//! non-atomic `fs::write`, the artifact copy was an atomic `NamedTempFile` +
//! `persist_noclobber` that also refuses to clobber a competing writer — two
//! independent implementations had drifted. This module is the artifact behavior
//! promoted to a shared home (atomic write wins: it cannot interleave a partial
//! sentinel with a concurrent writer). The setup wizard's machine-local state
//! is a NEW caller, not a former private copy. The session-marker copy is
//! deliberately not converged here yet: the `session` feature is orthogonal to
//! the `any(setup, tools, memory)` gate below, so folding it in is a
//! feature-graph change left to a follow-up (closing review 20261207, issue 1).
//! The name lives here rather than under `setup/` so the memory family doesn't
//! reach into `setup` for a mechanism that is not about setup.
//!
//! Deliberately NOT gated behind a single feature: the callers sit behind
//! `setup`, `tools` and `memory` respectively, so the module is compiled when
//! any of those are on (`lib.rs` gates it to that set). It uses `tempfile`,
//! which all three of those features already pull.
//!
//! Note this is not an access-control boundary: `git add -f` and files that
//! are already tracked bypass ignore rules. It only reduces *accidental*
//! additions.

use std::io::Write;
use std::path::Path;

/// Publish a wildcard-only `.gitignore` (contents `*\n`) into `dir` if it does
/// not already have one. Existing ignore files are preserved, as is a sentinel
/// that a competing writer just landed first.
///
/// Returns an error if the marker cannot be created or is not a regular file.
/// Callers that require wildcard coverage must also verify the existing rules.
pub fn ensure_gitignore_sentinel(dir: &Path) -> std::io::Result<()> {
    let sentinel = dir.join(".gitignore");
    match std::fs::symlink_metadata(&sentinel) {
        Ok(meta) if meta.file_type().is_file() => return Ok(()),
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "machine-local .gitignore must be a regular file",
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // Publish only complete contents, without overwriting a competing writer.
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(b"*\n")?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(&sentinel) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
            if std::fs::symlink_metadata(&sentinel)?.file_type().is_file() {
                Ok(())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "machine-local .gitignore must be a regular file",
                ))
            }
        }
        Err(e) => Err(e.error),
    }
}

/// Require an effective wildcard rule before creating setup's local files.
/// Preserve custom ignore files and let the caller report insufficient coverage.
#[cfg(feature = "setup")]
pub(crate) fn require_wildcard(dir: &Path) -> std::io::Result<()> {
    ensure_gitignore_sentinel(dir)?;
    let path = dir.join(".gitignore");
    let rules = std::fs::read_to_string(&path)?;
    let wildcard = rules
        .lines()
        .rev()
        .map(|line| line.trim_end_matches(' '))
        .find(|line| *line == "*" || line.starts_with('!'))
        == Some("*");
    if !wildcard {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} needs a wildcard ignore rule (*) without later exceptions to protect setup state", path.display()),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_gitignored_by_local_sentinel(dir: &std::path::Path) -> std::io::Result<bool> {
        let sentinel = dir.join(".gitignore");
        Ok(sentinel.is_file()
            && std::fs::read_to_string(sentinel)?
                .lines()
                .any(|l| l.trim() == "*"))
    }

    #[test]
    fn a_fresh_dir_gets_a_wildcard_sentinel() {
        let dir = tempfile::tempdir().unwrap();
        ensure_gitignore_sentinel(dir.path()).unwrap();
        assert!(is_gitignored_by_local_sentinel(dir.path()).unwrap());
    }

    #[test]
    fn an_existing_gitignore_is_never_clobbered() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "/keep-me\n").unwrap();
        ensure_gitignore_sentinel(dir.path()).unwrap();
        let contents = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(contents, "/keep-me\n");
    }

    #[test]
    fn a_non_regular_gitignore_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".gitignore")).unwrap();
        assert!(ensure_gitignore_sentinel(dir.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_gitignore_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real");
        std::fs::write(&target, "x").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(".gitignore")).unwrap();
        assert!(ensure_gitignore_sentinel(dir.path()).is_err());
    }

    #[test]
    fn a_write_failure_is_propagated_not_swallowed() {
        // Make the parent a FILE so `NamedTempFile::new_in(dir)` fails.
        let dir = tempfile::tempdir().unwrap();
        let not_a_dir = dir.path().join("f");
        std::fs::write(&not_a_dir, "x").unwrap();
        assert!(ensure_gitignore_sentinel(&not_a_dir).is_err());
    }
}
