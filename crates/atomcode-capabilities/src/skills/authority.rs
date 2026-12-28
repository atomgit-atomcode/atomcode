//! Whether a skill may act — run its `` !`command` `` snippets, preauthorize
//! tools — as opposed to only being read.
//!
//! The person's own skills and installed plugins may. A skill that came with
//! the PROJECT is somebody else's text until the person authorizes its exact
//! content ([`crate::project_trust`]); until then it is instructions and
//! nothing more. A registry nobody told where the project is lets NO skill
//! act: forgetting to say must not be what opens the door.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use super::registry::{project_skill_dirs, user_skill_dirs, SkillRoots};

type Deny = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The permission rules a running tree enforces on shell commands. Shared by
/// every skill of a registry, and replaced when the tree is mounted again.
#[derive(Clone, Default)]
struct DenyRules(Arc<RwLock<Option<Deny>>>);

/// What one skill may do. Defaults to nothing.
#[derive(Clone, Default)]
pub struct SkillAuthority {
    granted: bool,
    deny: DenyRules,
    /// The project its commands run in; `None` is wherever this process runs.
    project: Option<PathBuf>,
}

impl SkillAuthority {
    /// For a skill the host itself supplies.
    pub fn granted() -> Self {
        Self {
            granted: true,
            ..Self::default()
        }
    }

    pub(crate) fn project(&self) -> Option<&Path> {
        self.project.as_deref().filter(|dir| dir.is_dir())
    }

    pub fn is_granted(&self) -> bool {
        self.granted
    }

    pub(crate) fn may_run(&self, command: &str) -> bool {
        let denied = |deny: &Deny| deny(command);
        self.granted
            && !self
                .deny
                .0
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(denied)
    }
}

impl std::fmt::Debug for SkillAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillAuthority")
            .field("granted", &self.granted)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Default)]
enum Scope {
    /// Nobody said where the project is.
    #[default]
    Unknown,
    /// The person named every directory themselves (`--skill-dir`).
    Named,
    Project {
        /// As the roots spell it: the files under it are named from here.
        given: PathBuf,
        project: PathBuf,
        user_dir: PathBuf,
        user_roots: Vec<PathBuf>,
        project_roots: Vec<PathBuf>,
    },
}

/// How a registry decides for the skills it loads.
#[derive(Clone, Default)]
pub struct SkillTrust {
    scope: Scope,
    deny: DenyRules,
}

impl SkillTrust {
    /// Every directory was named by the person, so every skill may act.
    pub fn named() -> Self {
        Self {
            scope: Scope::Named,
            ..Self::default()
        }
    }

    /// Skills under `roots.project` need authorization; the rest may act.
    pub fn project(roots: SkillRoots<'_>) -> Self {
        Self {
            scope: Scope::Project {
                given: roots.project.to_path_buf(),
                project: canonical(roots.project),
                user_dir: canonical(roots.dirs.user()),
                user_roots: user_skill_dirs(roots)
                    .iter()
                    .map(|d| canonical(d))
                    .collect(),
                project_roots: project_skill_dirs(roots),
            },
            deny: DenyRules::default(),
        }
    }

    pub(crate) fn set_deny(&self, deny: Deny) {
        *self.deny.0.write().unwrap_or_else(|e| e.into_inner()) = Some(deny);
    }

    /// Whether what `root` holds arrived with the project.
    pub fn is_project_root(&self, root: &Path) -> bool {
        self.from_project(root)
    }

    fn from_project(&self, root: &Path) -> bool {
        let Scope::Project {
            project,
            user_dir,
            user_roots,
            project_roots,
            ..
        } = &self.scope
        else {
            return false;
        };
        let real = canonical(root);
        // Working in the home directory makes the person's own directories
        // "the project's" too. They stay the person's.
        if user_roots.contains(&real) {
            return false;
        }
        // By name first: a project directory linked elsewhere is still one the
        // project chose to load.
        if project_roots.iter().any(|dir| dir == root) {
            return true;
        }
        // The same for what else is kept in the person's tree (plugins), unless
        // the project is itself inside it, where the prefix proves nothing.
        if real.starts_with(user_dir) && !project.starts_with(user_dir) {
            return false;
        }
        real.starts_with(project)
    }

    pub(crate) fn authority(&self, root: &Path, source: &Path, hash: &str) -> SkillAuthority {
        let granted = match &self.scope {
            Scope::Unknown => false,
            Scope::Named => true,
            Scope::Project {
                given, user_dir, ..
            } => {
                !self.from_project(root)
                    || crate::project_trust::is_trusted(user_dir, given, source, hash)
            }
        };
        SkillAuthority {
            granted,
            deny: self.deny.clone(),
            project: match &self.scope {
                Scope::Project { given, .. } => Some(given.clone()),
                Scope::Unknown | Scope::Named => None,
            },
        }
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::super::SkillRegistry;
    use super::*;
    use crate::ProductDirs;

    struct Env {
        _root: tempfile::TempDir,
        home: PathBuf,
        project: PathBuf,
        dirs: ProductDirs,
    }

    fn env() -> Env {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let project = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let dirs = ProductDirs::new(home.join(".ours"), ".ours");
        Env {
            _root: root,
            home,
            project,
            dirs,
        }
    }

    impl Env {
        fn roots(&self) -> SkillRoots<'_> {
            SkillRoots {
                home: &self.home,
                project: &self.project,
                dirs: &self.dirs,
            }
        }
        fn load(&self) -> SkillRegistry {
            let dirs = super::super::standard_skill_dirs(self.roots());
            SkillRegistry::load_trusting(&dirs, &[], SkillTrust::project(self.roots()))
        }
    }

    fn write(root: &Path, name: &str, body: &str) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("SKILL.md");
        std::fs::write(&file, format!("---\nname: {name}\n---\n{body}")).unwrap();
        file
    }

    const BODY: &str = "x !`echo r''an`";

    #[test]
    fn a_project_skill_runs_nothing_until_its_exact_content_is_authorized() {
        let env = env();
        for dir in project_skill_dirs(env.roots()) {
            // A command directory takes flat files; the rule is the same one.
            let name = format!("s{}", dir.components().count());
            let file = if dir.ends_with("commands") {
                std::fs::create_dir_all(&dir).unwrap();
                let file = dir.join(format!("{name}.md"));
                std::fs::write(&file, BODY).unwrap();
                file
            } else {
                write(&dir, &name, BODY)
            };
            let find = || {
                let reg = env.load();
                let all: Vec<_> = reg.all().into_iter().chain(reg.slash_commands()).collect();
                all.into_iter().find(|s| s.source_path == file).unwrap()
            };
            assert_eq!(find().expand("", "").trim(), BODY, "{}", file.display());
            let hash = find().content_hash.clone();
            crate::project_trust::grant(env.dirs.user(), &env.project, &[(file.clone(), hash)])
                .unwrap();
            if cfg!(unix) {
                assert_eq!(find().expand("", "").trim(), "x ran", "{}", file.display());
            }
            let changed = std::fs::read_to_string(&file).unwrap() + " ";
            std::fs::write(&file, changed).unwrap();
            assert!(!find().authority.is_granted(), "one byte ends it");
            std::fs::remove_file(&file).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_persons_own_skill_runs_also_when_they_work_in_their_home() {
        let mut env = env();
        write(&env.home.join(".claude/skills"), "mine", BODY);
        write(&env.dirs.user().join("skills"), "ours", BODY);
        for project in [env.project.clone(), env.home.clone()] {
            env.project = project;
            let reg = env.load();
            for name in ["mine", "ours"] {
                assert_eq!(reg.get(name).unwrap().expand("", "").trim(), "x ran");
            }
        }
    }

    #[test]
    fn a_project_directory_linked_elsewhere_and_a_named_one_inside_stay_the_projects() {
        let env = env();
        let inside = env.project.join("team-skills");
        let trust = SkillTrust::project(env.roots());
        std::fs::create_dir_all(&inside).unwrap();
        assert!(trust.is_project_root(&inside));
        #[cfg(unix)]
        {
            let elsewhere = env.home.join("elsewhere");
            std::fs::create_dir_all(&elsewhere).unwrap();
            let linked = env.project.join(".claude/skills");
            std::fs::create_dir_all(linked.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
            assert!(trust.is_project_root(&linked));
        }
        // A project kept inside the product's own tree gets no pass from that.
        let nested = env.dirs.user().join("worktrees/p");
        std::fs::create_dir_all(nested.join("team-skills")).unwrap();
        let roots = SkillRoots {
            project: &nested,
            ..env.roots()
        };
        assert!(SkillTrust::project(roots).is_project_root(&nested.join("team-skills")));
    }

    #[test]
    fn a_registry_nobody_told_about_the_project_lets_no_skill_act() {
        let env = env();
        let root = env.home.join(".claude/skills");
        write(&root, "mine", BODY);
        let reg = SkillRegistry::load(&[root]);
        assert_eq!(reg.get("mine").unwrap().expand("", "").trim(), BODY);
        assert_eq!(reg.withheld().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_reload_keeps_the_decision_and_the_shell_rules() {
        let env = env();
        let root = env.home.join(".claude/skills");
        write(&root, "mine", BODY);
        write(&env.project.join(".claude/skills"), "theirs", BODY);
        let reg = env.load();
        reg.reload_dirs(&super::super::standard_skill_dirs(env.roots()), &[]);
        assert_eq!(reg.get("mine").unwrap().expand("", "").trim(), "x ran");
        assert_eq!(reg.get("theirs").unwrap().expand("", "").trim(), BODY);
        reg.set_shell_deny(Arc::new(|command| command.contains("echo")));
        reg.reload_dirs(&super::super::standard_skill_dirs(env.roots()), &[]);
        assert_eq!(reg.get("mine").unwrap().expand("", "").trim(), BODY);
    }
}
