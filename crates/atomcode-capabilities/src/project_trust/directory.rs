//! User choices for workspace approvals. Never grants a project file or MCP
//! server permission to run; [`revoke`] takes such grants back along with the
//! trust. Older file-trust writers cannot erase these choices.

use crate::product_dirs::DIRECTORY_TRUST_FILE as FILE;
use crate::ProductDirs;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Trusted,
    Restricted,
}

/// A failure names the file: the person has to repair or remove it by hand,
/// because a choice that cannot be read is never overwritten.
pub fn list(dirs: &ProductDirs) -> io::Result<BTreeMap<PathBuf, Decision>> {
    let file = dirs.user().join(FILE);
    let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", shown(&file)));
    match fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| named(e.into())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(named(e)),
    }
}

/// A directory as its owner writes it. Windows canonical paths lose their
/// `\\?\` prefix; what would redraw the line or hide in it is spelled out.
pub fn shown(path: &Path) -> String {
    let text = path.display().to_string();
    let text = crate::pathnorm::strip_verbatim(&text);
    // `escape_debug` also doubles separators and quotes, which are plain here.
    let plain = ['\\', '\'', '"'];
    text.split_inclusive(plain)
        .flat_map(|piece| {
            let body = piece.trim_end_matches(plain);
            [body.escape_debug().to_string(), piece[body.len()..].into()]
        })
        .collect()
}

#[derive(Debug)]
pub struct Project {
    pub root: PathBuf,
    /// The choice in force here: the root's own, else a restriction on a
    /// directory above it, else that of the repository it is a worktree of.
    pub decision: Option<Decision>,
    /// The directory that choice was made for.
    pub chosen_at: Option<PathBuf>,
    /// It became a project after a session was opened here ([`opened`]).
    pub begun_here: bool,
}

impl Project {
    /// Nobody chose and nothing arrived with the directory, so there is no
    /// question to wait for. A recorded choice always counts.
    pub fn needs_no_choice(&self) -> bool {
        self.decision.is_none() && self.begun_here
    }
}

/// Directories a session was opened in while no project contained them. What
/// makes one of them a project afterwards — a manifest, `git init` — is the work
/// done there, not something a stranger wrote, so it must not start asking about
/// every step halfway through. Kept for the life of the process, because `/new`
/// and `/resume` mount the policy again in the same directory; opened by another
/// process, it is a project like any other and the person is asked.
static OPENED_WITHOUT_PROJECT: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// A session is opened in `cwd`, where the person can be asked for a choice.
/// Called before anything runs there.
pub fn opened(dirs: &ProductDirs, cwd: &Path) {
    if let (Ok(None), Ok(cwd)) = (lookup(dirs, cwd), fs::canonicalize(cwd)) {
        OPENED_WITHOUT_PROJECT
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(cwd);
    }
}

fn marker(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The main checkout `dir` is a linked worktree of. The pointer in `dir/.git`
/// arrived with the directory and proves nothing by itself: it is believed only
/// when the repository it names lists this very checkout, which whoever made
/// the directory cannot arrange.
fn main_checkout(dir: &Path) -> Option<PathBuf> {
    let link = dir.join(".git");
    if !fs::symlink_metadata(&link).ok()?.is_file() {
        return None;
    }
    let pointer = fs::read_to_string(&link).ok()?;
    let entry = dir.join(pointer.trim().strip_prefix("gitdir:")?.trim());
    let entry = entry.canonicalize().ok()?;
    let worktrees = entry.parent()?;
    let common = worktrees.parent()?;
    if worktrees.file_name()? != "worktrees" || common.file_name()? != ".git" {
        return None;
    }
    let back = fs::read_to_string(entry.join("gitdir")).ok()?;
    (entry.join(back.trim()).canonicalize().ok()? == link)
        .then(|| common.parent())?
        .map(Path::to_owned)
}

/// Find the nearest worktree without executing Git. Non-Git markers only
/// identify the directory opened by the user.
pub fn lookup(dirs: &ProductDirs, cwd: &Path) -> io::Result<Option<Project>> {
    let cwd = fs::canonicalize(cwd)?;
    let home = crate::pathutil::home_dir().and_then(|p| p.canonicalize().ok());
    let choices = list(dirs)?;
    let below_home = |path: &Path| path.parent().is_some() && Some(path) != home.as_deref();
    // A restriction covers what is inside it: a submodule or an unpacked
    // repository is not a way out. Trust stays with the directory it was given to.
    let decision = |path: &Path| {
        choices.get_key_value(path).or_else(|| {
            path.ancestors()
                .take_while(|dir| below_home(dir))
                .filter_map(|dir| choices.get_key_value(dir))
                .find(|(_, decision)| **decision == Decision::Restricted)
        })
    };
    let project = |path: &Path| {
        let opened = OPENED_WITHOUT_PROJECT
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let main = main_checkout(path);
        // `cwd` itself: a project made around the directory that was opened.
        let begun_here = opened.contains(path)
            || opened.contains(&cwd)
            || main.as_ref().is_some_and(|main| opened.contains(main));
        let chosen = decision(path).or_else(|| decision(main.as_deref()?));
        Some(Project {
            root: path.to_owned(),
            decision: chosen.map(|(_, decision)| *decision),
            chosen_at: chosen.map(|(at, _)| at.clone()),
            begun_here,
        })
    };
    for dir in cwd.ancestors().take_while(|dir| below_home(dir)) {
        if marker(&dir.join(".git"))? || choices.get(dir) == Some(&Decision::Restricted) {
            return Ok(project(dir));
        }
    }
    if below_home(&cwd) {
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

/// Stop trusting the project at `root`, and take back what was authorized to run
/// there and wherever else that choice is the one in force: its subdirectories,
/// and the worktrees that follow it. A repository with a choice of its own keeps
/// its grants. `true` when there was anything to take back.
pub fn revoke(dirs: &ProductDirs, cwd: &Path, root: &Path) -> io::Result<bool> {
    set(dirs, cwd, root, Decision::Restricted)?;
    let follows = |dir: &Path| match lookup(dirs, dir) {
        Ok(project) => project.is_some_and(|p| p.chosen_at.as_deref() == Some(root)),
        // A directory that is gone goes with the project it was in.
        Err(_) => dir.starts_with(root),
    };
    let files = super::revoke_where(dirs.user(), follows);
    #[cfg(feature = "mcp")]
    let servers = crate::mcp::trust::untrust_where(dirs.user(), follows).map_err(io::Error::other);
    #[cfg(not(feature = "mcp"))]
    let servers: io::Result<bool> = Ok(false);
    // Neither store keeps the other from being cleared.
    Ok(files? | servers?)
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

    /// `git worktree add`, as Git writes it on disk.
    fn worktree(repo: &Path, at: &Path) {
        let entry = repo.join(".git/worktrees").join(at.file_name().unwrap());
        fs::create_dir_all(&entry).unwrap();
        fs::create_dir_all(at).unwrap();
        let link = at.join(".git");
        fs::write(&link, format!("gitdir: {}\n", entry.display())).unwrap();
        fs::write(entry.join("gitdir"), format!("{}\n", link.display())).unwrap();
    }

    #[test]
    fn a_worktree_follows_its_repository_until_it_has_a_choice_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dirs = ProductDirs::new(root.join("user"), ".test");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let (inside, beside) = (repo.join(".worktrees/a"), root.join("b"));
        worktree(&repo, &inside);
        worktree(&repo, &beside);
        let choice = |dir: &Path| lookup(&dirs, dir).unwrap().unwrap().decision;
        for dir in [&inside, &beside] {
            assert_eq!(choice(dir), None);
            assert_eq!(&lookup(&dirs, dir).unwrap().unwrap().root, dir);
        }
        for decision in [Decision::Trusted, Decision::Restricted] {
            set(&dirs, &repo, &repo, decision).unwrap();
            assert_eq!(choice(&inside), Some(decision));
            assert_eq!(choice(&beside), Some(decision));
        }
        set(&dirs, &beside, &beside, Decision::Trusted).unwrap();
        assert_eq!(choice(&beside), Some(Decision::Trusted));
        assert_eq!(choice(&inside), Some(Decision::Restricted));
    }

    /// The pointer travels with the directory, so anyone can write one.
    #[test]
    fn pointing_at_a_trusted_repository_earns_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dirs = ProductDirs::new(root.join("user"), ".test");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let real = root.join("real");
        worktree(&repo, &real);
        set(&dirs, &repo, &repo, Decision::Trusted).unwrap();
        assert_eq!(
            lookup(&dirs, &real).unwrap().unwrap().decision,
            Some(Decision::Trusted)
        );
        let unpacked = root.join("unpacked");
        fs::create_dir(&unpacked).unwrap();
        fs::copy(real.join(".git"), unpacked.join(".git")).unwrap();
        assert_eq!(lookup(&dirs, &unpacked).unwrap().unwrap().decision, None);
        #[cfg(unix)]
        {
            fs::remove_file(unpacked.join(".git")).unwrap();
            std::os::unix::fs::symlink(real.join(".git"), unpacked.join(".git")).unwrap();
            assert_eq!(lookup(&dirs, &unpacked).unwrap().unwrap().decision, None);
        }
    }

    #[test]
    fn a_restriction_covers_the_repositories_inside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dirs = ProductDirs::new(root.join("user"), ".test");
        let repo = root.join("repo");
        let module = repo.join("vendor/lib");
        fs::create_dir_all(repo.join(".git/modules/lib")).unwrap();
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join(".git"), "gitdir: ../../.git/modules/lib").unwrap();
        let found = || lookup(&dirs, &module).unwrap().unwrap();
        set(&dirs, &repo, &repo, Decision::Trusted).unwrap();
        assert_eq!(found().decision, None, "trust stays where it was given");
        set(&dirs, &repo, &repo, Decision::Restricted).unwrap();
        assert_eq!(found().decision, Some(Decision::Restricted));
        assert_eq!(found().root, module);
        set(&dirs, &module, &module, Decision::Trusted).unwrap();
        assert_eq!(found().decision, Some(Decision::Trusted));
    }

    /// Trust is given once for the directory and what it brings, so it is taken
    /// back once too, everywhere that choice holds and nowhere else.
    #[test]
    fn revoking_takes_back_what_was_authorized_wherever_the_choice_holds() {
        use super::super::{digest, grant, is_trusted};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dirs = ProductDirs::new(root.join("user"), ".test");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let (sub, beside) = (repo.join("sub"), root.join("beside"));
        let (own, module) = (root.join("own"), repo.join("vendor/lib"));
        let (other, gone) = (root.join("other"), repo.join("gone"));
        worktree(&repo, &beside);
        worktree(&repo, &own);
        for dir in [&sub, &gone, &module.join(".git"), &other.join(".git")] {
            fs::create_dir_all(dir).unwrap();
        }
        let all = [&repo, &sub, &beside, &own, &module, &other, &gone];
        for dir in all {
            fs::write(dir.join(".hooks.json"), "hooks").unwrap();
            let servers = r#"{"mcpServers":{"docs":{"command":"docs"}}}"#;
            fs::write(dir.join(".mcp.json"), servers).unwrap();
            let file = (dir.join(".hooks.json"), digest(b"hooks"));
            grant(dirs.user(), dir, &[file]).unwrap();
            #[cfg(feature = "mcp")]
            crate::mcp::trust::trust_project(dir, dirs.user()).unwrap();
        }
        for dir in [&repo, &own, &module, &other] {
            set(&dirs, dir, dir, Decision::Trusted).unwrap();
        }
        fs::remove_dir_all(&gone).unwrap();

        // From a subdirectory, the way the command is given in one.
        assert!(revoke(&dirs, &sub, &repo).unwrap());
        let choice = |dir: &Path| lookup(&dirs, dir).unwrap().unwrap().decision;
        assert_eq!(choice(&sub), Some(Decision::Restricted));
        // One that is made again is not the one that was reviewed.
        fs::create_dir_all(&gone).unwrap();
        for file in [".hooks.json", ".mcp.json"] {
            fs::copy(repo.join(file), gone.join(file)).unwrap();
        }
        let kept = |dir: &Path| {
            let hooks = dir.join(".hooks.json");
            let files = is_trusted(dirs.user(), dir, &hooks, &digest(b"hooks"));
            #[cfg(feature = "mcp")]
            assert_eq!(
                crate::mcp::trust::is_server_trusted(dir, dirs.user(), "docs"),
                files,
                "{}",
                dir.display()
            );
            files
        };
        assert_eq!(
            all.map(|dir| kept(dir)),
            [false, false, false, true, true, true, false]
        );
        assert!(!revoke(&dirs, &repo, &repo).unwrap(), "nothing is left");
    }

    /// What is made in an empty directory is the work itself; what was there
    /// before, or came with a repository inside it, still needs a choice.
    #[test]
    fn a_project_begun_in_an_opened_directory_needs_no_choice() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dirs = ProductDirs::new(root.join("user"), ".test");
        let found = |dir: &Path| lookup(&dirs, dir).unwrap().unwrap();
        for made in ["package.json", "Cargo.toml", "AGENTS.md", ".git"] {
            let dir = root.join(format!("new-{made}"));
            fs::create_dir(&dir).unwrap();
            opened(&dirs, &dir);
            assert!(lookup(&dirs, &dir).unwrap().is_none());
            fs::create_dir(dir.join(made)).unwrap();
            assert!(found(&dir).needs_no_choice(), "{made}");
            // Opened again while it is a project: still the one begun here.
            opened(&dirs, &dir);
            assert!(found(&dir).needs_no_choice(), "{made}, again");
        }

        // `git init` above the directory that was opened, then a look from both.
        let outer = root.join("outer");
        fs::create_dir_all(outer.join("app")).unwrap();
        opened(&dirs, &outer.join("app"));
        fs::create_dir(outer.join(".git")).unwrap();
        assert!(found(&outer.join("app")).needs_no_choice());
        assert!(!found(&outer).needs_no_choice(), "nobody opened it");

        let arrived = root.join("arrived");
        fs::create_dir_all(arrived.join(".git")).unwrap();
        opened(&dirs, &arrived);
        assert!(!found(&arrived).needs_no_choice(), "it was a project");
        let nested = root.join("new-.git/vendor");
        fs::create_dir_all(nested.join(".git")).unwrap();
        assert!(!found(&nested).needs_no_choice(), "a repository of its own");

        // Its own worktrees follow it, as they follow a choice.
        let copy = root.join("copy");
        worktree(&root.join("new-.git"), &copy);
        assert!(found(&copy).needs_no_choice());
        worktree(&arrived, &root.join("other-copy"));
        assert!(!found(&root.join("other-copy")).needs_no_choice());

        let begun = root.join("new-package.json");
        set(&dirs, &begun, &begun, Decision::Restricted).unwrap();
        assert!(!found(&begun).needs_no_choice(), "the person chose");
        assert_eq!(found(&begun).decision, Some(Decision::Restricted));
    }

    #[test]
    fn a_directory_is_shown_the_way_its_owner_writes_it() {
        for (path, text) in [
            (r"\\?\C:\Users\me\proj", r"C:\Users\me\proj"),
            (r"\\?\UNC\host\share\proj", r"\\host\share\proj"),
            ("/home/me/it's \"here\"/项目", "/home/me/it's \"here\"/项目"),
            ("/a\u{1b}[2J/b\u{202e}c\nd", r"/a\u{1b}[2J/b\u{202e}c\nd"),
        ] {
            assert_eq!(shown(Path::new(path)), text);
        }
    }

    #[test]
    fn malformed_choices_cannot_be_silently_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(tmp.path(), ".test");
        let file = tmp.path().join(FILE);
        fs::write(&file, "{").unwrap();
        let error = lookup(&dirs, tmp.path()).unwrap_err().to_string();
        assert!(error.contains(FILE), "{error}");
        assert!(set(&dirs, tmp.path(), tmp.path(), Decision::Trusted).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "{");
    }
}
