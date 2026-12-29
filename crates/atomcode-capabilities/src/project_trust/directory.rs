//! User choices for workspace approvals. Never grants a project file or MCP
//! server permission to run. Older file-trust writers cannot erase these choices.

use crate::product_dirs::DIRECTORY_TRUST_FILE as FILE;
use crate::ProductDirs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Trusted,
    Restricted,
}

pub fn list(dirs: &ProductDirs) -> io::Result<BTreeMap<PathBuf, Decision>> {
    match fs::read(dirs.user().join(FILE)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

#[derive(Debug)]
pub struct Project {
    pub root: PathBuf,
    pub decision: Option<Decision>,
}

fn marker(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Find the nearest worktree without executing Git or following a gitdir
/// pointer. Non-Git markers only identify the directory opened by the user.
pub fn lookup(dirs: &ProductDirs, cwd: &Path) -> io::Result<Option<Project>> {
    let cwd = fs::canonicalize(cwd)?;
    let home = crate::pathutil::home_dir().and_then(|p| p.canonicalize().ok());
    let choices = list(dirs)?;
    let project = |path: &Path| {
        Some(Project {
            root: path.to_owned(),
            decision: choices.get(path).copied(),
        })
    };
    for dir in cwd.ancestors().take_while(|p| p.parent().is_some()) {
        if Some(dir) == home.as_deref() {
            break;
        }
        if marker(&dir.join(".git"))? || choices.get(dir) == Some(&Decision::Restricted) {
            return Ok(project(dir));
        }
    }
    if cwd.parent().is_some() && Some(&cwd) != home.as_ref() {
        let local = dirs.project(&cwd);
        if choices.contains_key(&cwd)
            || marker(&local.join("settings.json"))?
            || marker(&local.join("settings.local.json"))?
            || marker(&local.join("skills"))?
        {
            return Ok(project(&cwd));
        }
        for name in [
            ".hooks.json",
            ".mcp.json",
            ".claude",
            "Cargo.toml",
            "package.json",
            "pyproject.toml",
            "go.mod",
            "AGENTS.md",
        ] {
            if marker(&cwd.join(name))? {
                return Ok(project(&cwd));
            }
        }
    }
    Ok(None)
}

/// Store only the exact canonical root displayed to the person. Recheck the
/// target after the prompt, including a newly created nested worktree.
pub fn set(dirs: &ProductDirs, cwd: &Path, root: &Path, decision: Decision) -> io::Result<()> {
    let _lock = super::StoreLock::take(dirs.user())?;
    if root.to_str().is_none()
        || !root.is_dir()
        || lookup(dirs, cwd)?.is_none_or(|p| p.root != root)
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut choices = list(dirs)?;
    choices.insert(root.to_owned(), decision);
    super::save_json(dirs.user(), dirs.user().join(FILE), &choices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_worktree_and_exact_choices_survive_reopening() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dirs = ProductDirs::new(root.join("user"), ".test");
        let repo = root.join("repo");
        let sub = repo.join("sub");
        fs::create_dir_all(&sub).unwrap();
        assert!(lookup(&dirs, &sub).unwrap().is_none());
        fs::create_dir(repo.join(".git")).unwrap();
        assert_eq!(lookup(&dirs, &sub).unwrap().unwrap().root, repo);
        set(&dirs, &sub, &repo, Decision::Trusted).unwrap();
        assert_eq!(
            lookup(&dirs, &sub).unwrap().unwrap().decision,
            Some(Decision::Trusted)
        );
        #[cfg(unix)]
        {
            let alias = root.join("alias");
            std::os::unix::fs::symlink(&sub, &alias).unwrap();
            assert_eq!(lookup(&dirs, &alias).unwrap().unwrap().root, repo);
        }
        fs::write(sub.join(".git"), "gitdir: elsewhere").unwrap();
        assert!(set(&dirs, &sub, &repo, Decision::Trusted).is_err());
        assert_eq!(lookup(&dirs, &sub).unwrap().unwrap().decision, None);
        set(&dirs, &sub, &sub, Decision::Restricted).unwrap();
        assert_eq!(list(&dirs).unwrap().len(), 2);
        assert!(!super::super::store_path(dirs.user()).exists());
    }

    #[test]
    fn malformed_choices_cannot_be_silently_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(tmp.path(), ".test");
        let file = tmp.path().join(FILE);
        fs::write(&file, "{").unwrap();
        assert!(lookup(&dirs, tmp.path()).is_err());
        assert!(set(&dirs, tmp.path(), tmp.path(), Decision::Trusted).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "{");
    }
}
