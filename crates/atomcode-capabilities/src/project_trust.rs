//! Which files of a project may run commands on this person's machine.
//!
//! A repository is somebody else's text until the person says otherwise, and
//! some of that text is commands: `.hooks.json`, and the shell snippets in a
//! project skill. Some of it waives the question before a command: the
//! `permissions.allow` rules of a project's settings files. Each such file
//! counts only while its EXACT bytes are the ones
//! the person authorized for that project directory. An edit, a pull or a move
//! of the project ends the authorization.
//!
//! MCP servers have a store of their own (`mcp::trust`), by server rather than by
//! file. The person decides about both at once; neither authorizes the other.
//!
//! What this does not cover: the scripts an authorized file calls. Only the
//! file that holds the command is hashed.

pub mod directory;

use atomcode_i18n::product::{t, Msg};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    version: u32,
    /// Canonical project directory → project-relative file → SHA-256.
    #[serde(default)]
    projects: BTreeMap<String, BTreeMap<String, String>>,
}

/// `<user tree>/project_trust.json`.
pub fn store_path(user_dir: &Path) -> PathBuf {
    user_dir.join("project_trust.json")
}

/// SHA-256 of a file's bytes, as the store records it.
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Missing, unreadable or malformed reads as empty: nothing is authorized.
fn load(user_dir: &Path) -> Store {
    std::fs::read(store_path(user_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The canonical path, so a symlink alias names the same project and a
/// directory that cannot be resolved names none. Non-UTF-8 paths are refused
/// rather than written lossily, where two could become one key.
fn project_key(project: &Path) -> Option<String> {
    std::fs::canonicalize(project)
        .ok()?
        .to_str()
        .map(str::to_owned)
}

/// `file` as the project names it. Lexical first: a skill directory that is a
/// symlink is still known by the name the project gave it.
fn file_key(project: &Path, file: &Path) -> Option<String> {
    let relative = match file.strip_prefix(project) {
        Ok(relative) => relative.to_path_buf(),
        Err(_) => std::fs::canonicalize(file)
            .ok()?
            .strip_prefix(std::fs::canonicalize(project).ok()?)
            .ok()?
            .to_path_buf(),
    };
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    Some(relative.to_str()?.replace('\\', "/"))
}

/// Whether the person authorized exactly this content of `file` in `project`.
pub fn is_trusted(user_dir: &Path, project: &Path, file: &Path, hash: &str) -> bool {
    let (Some(project_key), Some(file_key)) = (project_key(project), file_key(project, file))
    else {
        return false;
    };
    load(user_dir)
        .projects
        .get(&project_key)
        .and_then(|files| files.get(&file_key))
        .is_some_and(|known| known == hash)
}

/// Authorize exactly `files` (path, hash) for `project`, replacing what was
/// authorized there before: a file that is gone does not keep its grant.
pub fn grant(user_dir: &Path, project: &Path, files: &[(PathBuf, String)]) -> std::io::Result<()> {
    let refused = |what: &Path| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            t(Msg::CapCannotAuthorize {
                what: &what.display().to_string(),
            })
            .into_owned(),
        )
    };
    let key = project_key(project).ok_or_else(|| refused(project))?;
    let mut granted = BTreeMap::new();
    for (file, hash) in files {
        granted.insert(
            file_key(project, file).ok_or_else(|| refused(file))?,
            hash.clone(),
        );
    }
    let _lock = StoreLock::take(user_dir)?;
    let mut store = load(user_dir);
    store.version = 1;
    store.projects.insert(key, granted);
    save(user_dir, &store)
}

/// Authorize one file on top of what `project` already has: for a file this
/// program just wrote on the person's say-so, when nothing else was reviewed.
pub fn grant_file(user_dir: &Path, project: &Path, file: &Path, hash: &str) -> std::io::Result<()> {
    let refused = |what: &Path| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            t(Msg::CapCannotAuthorize {
                what: &what.display().to_string(),
            })
            .into_owned(),
        )
    };
    let project_key = project_key(project).ok_or_else(|| refused(project))?;
    let file_key = file_key(project, file).ok_or_else(|| refused(file))?;
    let _lock = StoreLock::take(user_dir)?;
    let mut store = load(user_dir);
    store.version = 1;
    store
        .projects
        .entry(project_key)
        .or_default()
        .insert(file_key, hash.to_owned());
    save(user_dir, &store)
}

/// Held across one read-modify-write of the store, so two sessions recording
/// at once do not drop each other's grant. Unlocked explicitly: a child being
/// spawned holds a copy of the descriptor until it execs.
struct StoreLock(std::fs::File);

impl StoreLock {
    fn take(user_dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(user_dir)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(user_dir.join("project_trust.lock"))?;
        fs2::FileExt::lock_exclusive(&file)?;
        Ok(Self(file))
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

/// Forget `project`. `false` when nothing was authorized there.
pub fn revoke(user_dir: &Path, project: &Path) -> std::io::Result<bool> {
    match project_key(project) {
        Some(key) => revoke_where(user_dir, |dir| dir == Path::new(&key)),
        None => Ok(false),
    }
}

/// Forget every project directory `gone` names. `false` when there was none.
fn revoke_where(user_dir: &Path, gone: impl Fn(&Path) -> bool) -> std::io::Result<bool> {
    if !store_path(user_dir).exists() {
        return Ok(false);
    }
    let _lock = StoreLock::take(user_dir)?;
    let mut store = load(user_dir);
    let known = store.projects.len();
    store.projects.retain(|dir, _| !gone(Path::new(dir)));
    if store.projects.len() == known {
        return Ok(false);
    }
    save(user_dir, &store).map(|()| true)
}

fn save(user_dir: &Path, store: &Store) -> std::io::Result<()> {
    save_json(user_dir, store_path(user_dir), store)
}

fn save_json(user_dir: &Path, path: PathBuf, store: &impl Serialize) -> std::io::Result<()> {
    std::fs::create_dir_all(user_dir)?;
    let bytes = serde_json::to_vec_pretty(store)?;
    // A temp file in the same directory, then a rename: a reader sees the old
    // store or the new one. `tempfile` creates it 0600 on unix.
    let mut file = tempfile::NamedTempFile::new_in(user_dir)?;
    std::io::Write::write_all(&mut file, &bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map(|_| ()).map_err(|error| error.error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let (user, project) = (root.path().join("user"), root.path().join("project"));
        std::fs::create_dir_all(&project).unwrap();
        let file = project.join(".hooks.json");
        std::fs::write(&file, "one").unwrap();
        (root, user, project, file)
    }

    #[test]
    fn only_the_authorized_bytes_of_the_authorized_file_in_that_project_count() {
        let (root, user, project, file) = setup();
        let hash = digest(b"one");
        assert!(!is_trusted(&user, &project, &file, &hash), "off by default");
        grant(&user, &project, &[(file.clone(), hash.clone())]).unwrap();
        assert!(is_trusted(&user, &project, &file, &hash));
        assert!(
            !is_trusted(&user, &project, &file, &digest(b"two")),
            "content"
        );
        assert!(
            !is_trusted(&user, &project, &project.join("other"), &hash),
            "another file"
        );
        let copy = root.path().join("copy");
        std::fs::create_dir_all(&copy).unwrap();
        assert!(
            !is_trusted(&user, &copy, &copy.join(".hooks.json"), &hash),
            "another directory"
        );
        assert!(revoke(&user, &project).unwrap());
        assert!(!is_trusted(&user, &project, &file, &hash), "revoked");
        assert!(!revoke(&user, &project).unwrap());
    }

    #[test]
    fn a_broken_store_authorizes_nothing_and_a_new_grant_drops_old_files() {
        let (_root, user, project, file) = setup();
        let hash = digest(b"one");
        let old = project.join("old");
        grant(
            &user,
            &project,
            &[(file.clone(), hash.clone()), (old.clone(), hash.clone())],
        )
        .unwrap();
        grant(&user, &project, &[(file.clone(), hash.clone())]).unwrap();
        assert!(!is_trusted(&user, &project, &old, &hash));
        std::fs::write(store_path(&user), "{broken").unwrap();
        assert!(!is_trusted(&user, &project, &file, &hash));
    }

    #[test]
    fn granting_one_file_keeps_the_others() {
        let (_root, user, project, file) = setup();
        let hash = digest(b"one");
        grant(&user, &project, &[(file.clone(), hash.clone())]).unwrap();
        let second = project.join("settings.json");
        grant_file(&user, &project, &second, &hash).unwrap();
        assert!(is_trusted(&user, &project, &file, &hash));
        assert!(is_trusted(&user, &project, &second, &hash));
        grant_file(&user, &project, &second, &digest(b"two")).unwrap();
        assert!(!is_trusted(&user, &project, &second, &hash));
    }

    #[test]
    fn a_file_outside_the_project_cannot_be_authorized_for_it() {
        let (root, user, project, _) = setup();
        let outside = root.path().join("outside");
        std::fs::write(&outside, "x").unwrap();
        assert!(grant(&user, &project, &[(outside, digest(b"x"))]).is_err());
        let climbing = project.join("../outside");
        assert!(grant(&user, &project, &[(climbing, digest(b"x"))]).is_err());
    }
}
