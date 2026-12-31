//! JSON permission scopes resolved at the runtime's mount boundary.
//!
//! Do not fold these into the retained agent config: its TOML rules are the
//! baseline for every project, and a `/cd` must discard the previous project's
//! JSON grants. No process cwd or product-home environment lookup lives here.
//!
//! A project's files came with the project. Their denies always count, since
//! they can only take permission away; their allows count only while the person
//! has authorized that exact content ([`project_trust`]).

use atomcode_config::i18n::{t, Msg};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use atomcode_capabilities::project_trust;
use atomcode_capabilities::tools::PermissionRules;
use atomcode_capabilities::ProductDirs;
use serde::Deserialize;

struct ProjectRules {
    cwd: Arc<std::sync::RwLock<PathBuf>>,
    root: PathBuf,
    dirs: ProductDirs,
    baseline: Arc<PermissionRules>,
    active: Arc<PermissionRules>,
}

pub(crate) fn project_rule_store(
    cwd: Arc<std::sync::RwLock<PathBuf>>,
    root: PathBuf,
    dirs: ProductDirs,
    baseline: Arc<PermissionRules>,
    active: Arc<PermissionRules>,
) -> Arc<dyn atomcode_capabilities::tools::approval::ProjectRuleStore> {
    Arc::new(ProjectRules {
        cwd,
        root,
        dirs,
        baseline,
        active,
    })
}

#[async_trait::async_trait]
impl atomcode_capabilities::tools::approval::ProjectRuleStore for ProjectRules {
    fn explanation(&self, call: &atomcode_kernel::tool::ToolCall) -> String {
        let Ok(cwd) = self.cwd.read() else {
            return t(Msg::RunWorkingDirectoryUnavailableApprovalRequired).into();
        };
        if *cwd != self.root {
            return t(Msg::RunProjectChangedApprovalStale).into();
        }
        let cause = serde_json::from_str::<serde_json::Value>(&call.arguments)
            .ok()
            .and_then(|v| {
                v.get("command")
                    .and_then(|c| c.as_str())
                    .and_then(atomcode_capabilities::tools::bash::check_destructive_command)
            })
            .unwrap_or_else(|| t(Msg::RunToolRequiresApprovalUnderOrdinarySafety).into());
        format!(
            "{cause}\n{}",
            self.active.explanation(
                &atomcode_capabilities::tools::SensitivePaths::of(&self.dirs),
                &call.name,
                &call.arguments,
                &cwd
            )
        )
    }

    async fn propose(
        &self,
        call: &atomcode_kernel::tool::ToolCall,
    ) -> Option<atomcode_capabilities::tools::approval::ProjectRuleProposal> {
        if call.name != "bash" {
            return None;
        }
        let cwd = self.cwd.read().ok()?.clone();
        if cwd != self.root {
            return None;
        }
        let args: serde_json::Value = serde_json::from_str(&call.arguments).ok()?;
        let command = args.get("command")?.as_str()?;
        if command.trim().is_empty() || command.len() > 8192 {
            return None;
        }
        // The capabilities parser validates eligibility through the normal rule
        // matcher; no second shell parser or project directory lookup is introduced.
        // JSON preserves quotes, backslashes and wildcard characters as literal command bytes.
        let rule = format!("BashExact({})", serde_json::to_string(command).ok()?);
        let (candidate, invalid) = PermissionRules::parse(std::slice::from_ref(&rule), &[]);
        if !invalid.is_empty() {
            return None;
        }
        let sensitive = atomcode_capabilities::tools::SensitivePaths::of(&self.dirs);
        if sensitive
            .references_in(
                &call.arguments,
                &cwd,
                &atomcode_capabilities::world::LocalFs::unfenced(),
            )
            .await
        {
            return None;
        }
        if candidate.decide(&sensitive, &call.name, &call.arguments, &cwd)
            != atomcode_capabilities::tools::permission_rules::RuleDecision::Allow
        {
            return None;
        }
        let settings = load(&self.baseline, &self.dirs, &cwd).ok()?;
        if settings
            .rules
            .decide(&sensitive, &call.name, &call.arguments, &cwd)
            == atomcode_capabilities::tools::permission_rules::RuleDecision::Deny
        {
            return None;
        }
        let file = self.dirs.project(&cwd).join("settings.local.json");
        // Saving authorizes the file it writes. With allow rules already in it
        // that nobody reviewed, one approval would let all of them through.
        if settings.withheld.iter().any(|w| w.file == file) {
            return None;
        }
        Some(
            atomcode_capabilities::tools::approval::ProjectRuleProposal {
                rule,
                file: file.to_str()?.into(),
            },
        )
    }

    async fn save(
        &self,
        call: &atomcode_kernel::tool::ToolCall,
        proposal: &atomcode_capabilities::tools::approval::ProjectRuleProposal,
    ) -> Result<(), String> {
        if self.propose(call).await.as_ref() != Some(proposal) {
            return Err(t(Msg::RunProjectPolicyChangedProposalStale).into());
        }
        let path = PathBuf::from(&proposal.file);
        let rule = proposal.rule.clone();
        let sensitive = atomcode_capabilities::tools::SensitivePaths::of(&self.dirs);
        let root = self.root.clone();
        let user_dir = self.dirs.user().to_path_buf();
        tokio::task::spawn_blocking(move || {
            save_exact_rule(&path, &rule, &sensitive, &root, &user_dir)
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

/// Patch only permissions.allow under an advisory writer lock, then atomically
/// replace the file. Broken policy and symlinks are errors, never empty settings.
/// The lock one rule write holds, let go explicitly.
///
/// Closing the file is not enough on Unix: a child process being started at that
/// moment has a copy of the descriptor until it execs, and the lock lives as long
/// as any copy does. The next save, right behind this one, was refused as busy.
struct WriterLock(std::fs::File);

impl WriterLock {
    fn take(path: &Path) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        fs2::FileExt::try_lock_exclusive(&file)?;
        Ok(Self(file))
    }
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

fn save_exact_rule(
    path: &Path,
    rule: &str,
    sensitive: &atomcode_capabilities::tools::SensitivePaths,
    cwd: &Path,
    user_dir: &Path,
) -> Result<(), String> {
    use std::io::Write;
    let operation = || -> Result<(), Box<dyn std::error::Error>> {
        let directory = path
            .parent()
            .ok_or_else(|| t(Msg::RunMissingProjectSettingsDirectory))?;
        std::fs::create_dir_all(directory)?;
        if std::fs::symlink_metadata(directory)?
            .file_type()
            .is_symlink()
        {
            return Err(t(Msg::RunProjectSettingsDirectorySymlink).into());
        }
        let lock_path = directory.join("permission-rules.lock");
        if std::fs::symlink_metadata(&lock_path)
            .is_ok_and(|m| !m.is_file() || m.file_type().is_symlink())
        {
            return Err(t(Msg::RunInvalidPermissionWriterLock).into());
        }
        let _lock = WriterLock::take(&lock_path)?;
        let needs_trust = !same_directory(directory, user_dir);
        let mut trusted = true;
        let mut value = match std::fs::symlink_metadata(path) {
            Ok(meta)
                if meta.is_file()
                    && !meta.file_type().is_symlink()
                    && meta.len() <= 2 * 1024 * 1024 =>
            {
                let bytes = std::fs::read(path)?;
                trusted = !needs_trust
                    || project_trust::is_trusted(
                        user_dir,
                        cwd,
                        path,
                        &project_trust::digest(&bytes),
                    );
                serde_json::from_slice::<serde_json::Value>(&bytes)?
            }
            Ok(_) => return Err(t(Msg::RunSettingsRegularNonSymlinkJsonFile).into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => serde_json::json!({}),
            Err(e) => return Err(e.into()),
        };
        let settings: Settings = serde_json::from_value(value.clone())?;
        let (rules, invalid) =
            PermissionRules::parse(&settings.permissions.allow, &settings.permissions.deny);
        if !invalid.is_empty() {
            return Err(t(Msg::RunSettingsContainMalformedPermissionRules).into());
        }
        // Checked again here, under the lock: the file may have changed since
        // the rule was offered.
        if !trusted && !settings.permissions.allow.is_empty() {
            return Err(t(Msg::RunFileAllowRulesAuthorizedReviewThem).into());
        }
        let command: String = if let Some(encoded) = rule
            .strip_prefix("BashExact(")
            .and_then(|s| s.strip_suffix(')'))
        {
            serde_json::from_str(encoded)?
        } else {
            let command = rule
                .strip_prefix("Bash(")
                .and_then(|s| s.strip_suffix(')'))
                .ok_or_else(|| t(Msg::RunExpectedExactBashRule))?;
            if command.contains(['*', '?']) {
                return Err(t(Msg::RunProjectSaveCannotBroadenCommandWildcard).into());
            }
            command.to_owned()
        };
        if command.trim().is_empty() {
            return Err(t(Msg::RunEmptyCommand).into());
        }
        if rules.decide(
            sensitive,
            "bash",
            &serde_json::json!({"command":command}).to_string(),
            cwd,
        ) == atomcode_capabilities::tools::permission_rules::RuleDecision::Deny
        {
            return Err(t(Msg::RunDenyRuleNowBlocksCommand).into());
        }
        let root = value
            .as_object_mut()
            .ok_or_else(|| t(Msg::RunSettingsObject))?;
        let permissions = root
            .entry("permissions")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(|| t(Msg::RunPermissionsObject))?;
        let allows = permissions
            .entry("allow")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| t(Msg::RunPermissionsAllowArray))?;
        if !allows.iter().all(|v| v.is_string()) {
            return Err(t(Msg::RunPermissionsAllowContainsNonStringRule).into());
        }
        if allows.iter().any(|v| v.as_str() == Some(rule)) {
            return Ok(());
        }
        allows.push(serde_json::Value::String(rule.into()));
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        let mut bytes = serde_json::to_vec_pretty(&value)?;
        bytes.push(b'\n');
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        // First: a rule written but not authorized is refused at the next save too.
        if needs_trust {
            project_trust::grant_file(user_dir, cwd, path, &project_trust::digest(&bytes))?;
        }
        temporary.persist(path)?;
        Ok(())
    };
    operation().map_err(|error| error.to_string())
}

#[derive(Clone, Debug, Default)]
pub struct PermissionSettings {
    pub rules: Arc<PermissionRules>,
    /// Directories actually searched, including scopes with no file yet.
    pub directories: Vec<PathBuf>,
    /// Existing settings files, for the enforcing row's self-description.
    pub sources: Vec<PathBuf>,
    /// Project files whose allow rules do not count: nobody authorized them.
    pub withheld: Vec<WithheldAllows>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WithheldAllows {
    pub file: PathBuf,
    pub rules: usize,
}

/// A project settings file that waives approval for something, for the person
/// to review.
#[derive(Clone, Debug)]
pub struct ProjectAllowRules {
    pub file: PathBuf,
    /// Of the bytes `rules` was read from.
    pub hash: String,
    pub rules: Vec<String>,
    pub trusted: bool,
}

// JSON scopes import rules only. A TOML startup mode (or Claude's
// defaultMode) must not change the live mode on a capability reload or /cd.
#[derive(Default, Deserialize)]
#[serde(default)]
struct RuleSettings {
    allow: Vec<String>,
    deny: Vec<String>,
}

#[derive(Deserialize)]
struct Settings {
    #[serde(default)]
    permissions: RuleSettings,
}

const FILES: [&str; 2] = ["settings.json", "settings.local.json"];

/// The project's own directories, lowest precedence first.
fn project_directories(dirs: &ProductDirs, working_dir: &Path) -> [PathBuf; 2] {
    [working_dir.join(".claude"), dirs.project(working_dir)]
}

/// Working in the home directory makes the product's project tree and its user
/// tree one directory: those files are the person's own.
fn same_directory(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

struct SettingsFile {
    /// Of the bytes that were parsed.
    hash: String,
    permissions: RuleSettings,
}

/// `None` when there is no such file. Anything present but unusable is an
/// error: a deny rule must not be dropped in silence.
fn read_settings(path: &Path) -> Result<Option<SettingsFile>, String> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && std::fs::symlink_metadata(path)
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(error) => {
            return Err(t(Msg::RunCannotReadPermissions {
                path: &path.display().to_string(),
                error: &error.to_string(),
            })
            .into_owned())
        }
    };
    // A present but broken link is an unreadable policy, not an absent
    // one. Reject non-files before reading so a FIFO cannot park start.
    if !metadata.is_file() {
        return Err(t(Msg::RunInvalidPermissionSettingsExpectedRegularFile {
            path: &path.display().to_string(),
        })
        .into_owned());
    }
    let bytes = std::fs::read(path).map_err(|error| {
        t(Msg::RunCannotReadPermissions {
            path: &path.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
        t(Msg::RunInvalidPermissionSettings {
            path: &path.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    if !value.is_object() {
        return Err(t(Msg::RunInvalidPermissionSettingsExpectedJsonObject {
            path: &path.display().to_string(),
        })
        .into_owned());
    }
    if value
        .get("permissions")
        .is_some_and(|permissions| !permissions.is_object())
    {
        return Err(t(Msg::RunInvalidPermissionSettingsPermissionsObject {
            path: &path.display().to_string(),
        })
        .into_owned());
    }
    let settings: Settings = serde_json::from_value(value).map_err(|error| {
        t(Msg::RunInvalidPermissionSettings {
            path: &path.display().to_string(),
            error: &error.to_string(),
        })
        .into_owned()
    })?;
    let (_, invalid) =
        PermissionRules::parse(&settings.permissions.allow, &settings.permissions.deny);
    if !invalid.is_empty() {
        // Include the source, not arbitrary settings content, in the error.
        return Err(t(Msg::RunInvalidPermissionRuleExpectedToolTool {
            path: &path.display().to_string(),
        })
        .into_owned());
    }
    Ok(Some(SettingsFile {
        hash: project_trust::digest(&bytes),
        permissions: settings.permissions,
    }))
}

/// The project settings files that waive approval, authorized or not.
pub fn project_allow_rules(
    dirs: &ProductDirs,
    working_dir: &Path,
) -> Result<Vec<ProjectAllowRules>, String> {
    let mut found = Vec::new();
    for directory in project_directories(dirs, working_dir) {
        if same_directory(&directory, dirs.user()) {
            continue;
        }
        for name in FILES {
            let file = directory.join(name);
            let Some(settings) = read_settings(&file)? else {
                continue;
            };
            if settings.permissions.allow.is_empty() {
                continue;
            }
            found.push(ProjectAllowRules {
                trusted: project_trust::is_trusted(dirs.user(), working_dir, &file, &settings.hash),
                file,
                hash: settings.hash,
                rules: settings.permissions.allow,
            });
        }
    }
    Ok(found)
}

/// The project files whose allow rules the person has authorized, with the
/// content that is of. Unreadable settings authorize nothing; the mount refuses
/// them in its own words.
pub(crate) fn authorized_allows(dirs: &ProductDirs, working_dir: &Path) -> Vec<(PathBuf, String)> {
    project_allow_rules(dirs, working_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|found| found.trusted)
        .map(|found| (found.file, found.hash))
        .collect()
}

pub(crate) fn load(
    baseline: &PermissionRules,
    dirs: &ProductDirs,
    working_dir: &Path,
) -> Result<PermissionSettings, String> {
    let mut rules = baseline.clone();
    let mut sources = Vec::new();
    let mut withheld = Vec::new();
    let mut directories = vec![dirs.user().to_path_buf()];
    directories.extend(project_directories(dirs, working_dir));
    for directory in &directories {
        let own = same_directory(directory, dirs.user());
        for name in FILES {
            let path = directory.join(name);
            if sources.contains(&path) {
                continue;
            }
            let Some(settings) = read_settings(&path)? else {
                continue;
            };
            let RuleSettings { mut allow, deny } = settings.permissions;
            if !own
                && !allow.is_empty()
                && !project_trust::is_trusted(dirs.user(), working_dir, &path, &settings.hash)
            {
                withheld.push(WithheldAllows {
                    file: path.clone(),
                    rules: allow.len(),
                });
                allow.clear();
            }
            let (parsed, _) = PermissionRules::parse(&allow, &deny);
            rules.extend(parsed.with_source(path.display().to_string()));
            sources.push(path);
        }
    }
    Ok(PermissionSettings {
        rules: Arc::new(rules),
        directories,
        sources,
        withheld,
    })
}

impl PermissionSettings {
    pub(crate) fn describe(&self) -> String {
        let directories = self
            .directories
            .iter()
            .map(|path| format!("`{}`", path.display()))
            .collect::<Vec<_>>()
            .join(", ");
        let sources = self
            .sources
            .iter()
            .map(|path| format!("`{}`", path.display()))
            .collect::<Vec<_>>()
            .join(", ");
        let sources = if sources.is_empty() { "none" } else { &sources };
        let withheld = self
            .withheld
            .iter()
            .map(|w| format!("`{}` ({} rule(s))", w.file.display(), w.rules))
            .collect::<Vec<_>>()
            .join(", ");
        let withheld = if withheld.is_empty() {
            "none"
        } else {
            &withheld
        };
        format!(
            "PERMISSION SETTINGS. At mount this runtime reads `settings.json` and \
             `settings.local.json` in its product user directory, and in `.claude` and \
             its product directory under the working directory (no ancestor search). \
             Directories searched: {directories}. \
             Existing files read: {sources}. Only `permissions.allow` and `permissions.deny` \
             are consumed; other fields do not configure hooks or other settings. These \
             lists merge with config.toml permissions; deny wins across all files. Bare \
             tool denies hide the tool and block calls; command/path denies block only \
             matching calls. Allow skips ordinary approval, never a hard safety boundary. \
             Allow rules in the project's own files count only after the person authorizes \
             that exact content by running `atomcode trust` in the project; an edit ends \
             the authorization, and denies always count. Project files whose allow rules \
             are not authorized, so not in effect: {withheld}. \
             Settings are read again on a full tool-tree rebuild, including a directory \
             change or a new session. A model-only provider patch or a skills-only reload \
             preserves this tree's rules; edits do not change the current tree. Plugin hook \
             subprocesses use plugin trust, not Bash tool permission rules."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_capabilities::tools::{RuleDecision, SensitivePaths};

    #[test]
    fn exact_rule_writer_preserves_data_deduplicates_and_refuses_broken_policy() {
        let root = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let cwd = root.path().join("project");
        let path = dirs.project(&cwd).join("settings.local.json");
        let sensitive = SensitivePaths::of(&dirs);
        write(
            &path,
            serde_json::json!({"other":{"keep":1}, "permissions":{"allow":[], "deny":["Bash(rm -rf protected)"]}}),
        );
        save_exact_rule(&path, "Bash(rm -rf scratch)", &sensitive, &cwd, dirs.user()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        save_exact_rule(&path, "Bash(rm -rf scratch)", &sensitive, &cwd, dirs.user()).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["other"]["keep"], 1);
        assert_eq!(value["permissions"]["allow"].as_array().unwrap().len(), 1);
        assert!(save_exact_rule(
            &path,
            "Bash(rm -rf protected)",
            &sensitive,
            &cwd,
            dirs.user()
        )
        .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        for broken in [
            "{bad",
            r#"{"permissions":{"allow":false}}"#,
            r#"{"permissions":{"deny":[42]}}"#,
        ] {
            std::fs::write(&path, broken).unwrap();
            assert!(
                save_exact_rule(&path, "Bash(rm -rf scratch)", &sensitive, &cwd, dirs.user())
                    .is_err()
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_finished_write_frees_its_lock_though_a_starting_child_still_has_a_copy() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("permission-rules.lock");
        let lock = WriterLock::take(&path).unwrap();
        // What a fork leaves in the child until it execs.
        let _inherited = lock.0.try_clone().unwrap();
        assert!(WriterLock::take(&path).is_err());
        drop(lock);
        assert!(WriterLock::take(&path).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn exact_rule_writer_refuses_symlinks_and_an_active_writer_lock() {
        use fs2::FileExt;
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let cwd = root.path().join("project");
        let directory = dirs.project(&cwd);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("settings.local.json");
        let outside = root.path().join("outside.json");
        std::fs::write(&outside, "{}").unwrap();
        symlink(&outside, &path).unwrap();
        let sensitive = SensitivePaths::of(&dirs);
        assert!(
            save_exact_rule(&path, "Bash(rm -rf scratch)", &sensitive, &cwd, dirs.user()).is_err()
        );
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "{}");
        std::fs::remove_file(&path).unwrap();
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .open(directory.join("permission-rules.lock"))
            .unwrap();
        lock.lock_exclusive().unwrap();
        assert!(
            save_exact_rule(&path, "Bash(rm -rf scratch)", &sensitive, &cwd, dirs.user()).is_err()
        );
        assert!(!path.exists());
    }

    /// Windows counterpart of the criterion above. None of the writer's guarantees lean on
    /// `symlink(2)`: `LockFileEx` enforces the writer lock here as well, and a directory
    /// junction — which needs no elevation — is what `symlink_metadata` reports as a link on
    /// Windows. Real file symlinks require Developer Mode or elevation, so that branch stays
    /// covered by the unix criterion instead of making this one environment-dependent.
    #[cfg(windows)]
    #[test]
    fn exact_rule_writer_refuses_directory_junctions_and_an_active_writer_lock() {
        use fs2::FileExt;
        use std::os::windows::process::CommandExt;

        let root = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let cwd = root.path().join("project");
        let directory = dirs.project(&cwd);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("settings.local.json");
        let sensitive = SensitivePaths::of(&dirs);

        // A junction standing in for the settings directory must be refused rather than
        // written through to whatever it points at.
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let linked = root.path().join("settings-via-junction");
        let made = std::process::Command::new("cmd")
            .arg("/c")
            .raw_arg(format!(
                "mklink /J \"{}\" \"{}\"",
                linked.display(),
                outside.display()
            ))
            .output()
            .expect("spawn mklink");
        if made.status.success() && linked.exists() {
            let through = linked.join("settings.local.json");
            let error = save_exact_rule(
                &through,
                "Bash(rm -rf scratch)",
                &sensitive,
                &cwd,
                dirs.user(),
            )
            .unwrap_err();
            assert!(error.contains("symlink"), "{error}");
            assert!(!outside.join("settings.local.json").exists());
        } else {
            // No junction support in this environment: say so instead of passing silently.
            eprintln!(
                "skipping the junction half: mklink /J failed: {}",
                String::from_utf8_lossy(&made.stderr).trim()
            );
        }

        // A lock path occupied by a directory is not a writer lock.
        let lock_path = directory.join("permission-rules.lock");
        std::fs::create_dir_all(&lock_path).unwrap();
        let error = save_exact_rule(&path, "Bash(rm -rf scratch)", &sensitive, &cwd, dirs.user())
            .unwrap_err();
        assert!(error.contains("writer lock"), "{error}");
        assert!(!path.exists());
        std::fs::remove_dir(&lock_path).unwrap();

        // An active writer lock fails the save closed: `LockFileEx` rejects the second
        // handle with ERROR_LOCK_VIOLATION, the same outcome unix reaches through flock.
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        lock.try_lock_exclusive().unwrap();
        assert!(
            save_exact_rule(&path, "Bash(rm -rf scratch)", &sensitive, &cwd, dirs.user()).is_err()
        );
        assert!(!path.exists());
        let _ = FileExt::unlock(&lock);
    }

    #[tokio::test]
    async fn project_rule_proposals_are_bound_to_the_original_directory() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("old");
        let next = root.path().join("next");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&next).unwrap();
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let cwd = Arc::new(std::sync::RwLock::new(old.clone()));
        let rules = Arc::new(PermissionRules::default());
        let store =
            project_rule_store(cwd.clone(), old.clone(), dirs.clone(), rules.clone(), rules);
        let call = atomcode_kernel::tool::ToolCall {
            id: "call".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":"rm -rf scratch"}).to_string(),
        };
        let proposal = store.propose(&call).await.unwrap();
        *cwd.write().unwrap() = next.clone();
        assert!(store.save(&call, &proposal).await.is_err());
        assert!(!dirs.project(&old).join("settings.local.json").exists());
        assert!(!dirs.project(&next).join("settings.local.json").exists());
    }

    #[tokio::test]
    async fn windows_literal_rule_can_be_proposed_saved_and_reloaded() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let baseline = Arc::new(PermissionRules::default());
        let store = project_rule_store(
            Arc::new(std::sync::RwLock::new(project.clone())),
            project.clone(),
            dirs.clone(),
            baseline.clone(),
            baseline.clone(),
        );
        let command = r#"rm '\\?\C:\repo\GUARD_TARGET'"#;
        let call = atomcode_kernel::tool::ToolCall {
            id: "call".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":command}).to_string(),
        };
        let proposal = store
            .propose(&call)
            .await
            .expect("Windows prefix must not hide save option");
        assert!(proposal.rule.starts_with("BashExact("));
        store.save(&call, &proposal).await.unwrap();
        let loaded = load(&baseline, &dirs, &project).unwrap();
        let sensitive = SensitivePaths::of(&dirs);
        assert_eq!(
            loaded
                .rules
                .decide(&sensitive, "bash", &call.arguments, &project),
            RuleDecision::Allow
        );
        let different = serde_json::json!({"command":command.replace('?', "X")}).to_string();
        assert_eq!(
            loaded
                .rules
                .decide(&sensitive, "bash", &different, &project),
            RuleDecision::NoMatch
        );
    }

    /// What `atomcode trust` records.
    fn authorize(dirs: &ProductDirs, project: &Path) {
        let files: Vec<_> = project_allow_rules(dirs, project)
            .unwrap()
            .into_iter()
            .map(|found| (found.file, found.hash))
            .collect();
        project_trust::grant(dirs.user(), project, &files).unwrap();
    }

    fn decide(settings: &PermissionSettings, dirs: &ProductDirs, command: &str) -> RuleDecision {
        settings.rules.decide(
            &SensitivePaths::of(dirs),
            "bash",
            &serde_json::json!({ "command": command }).to_string(),
            Path::new("."),
        )
    }

    #[test]
    fn a_projects_allow_rules_wait_for_the_person_and_its_denies_do_not() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let none = PermissionRules::default();
        let files = [
            project.join(".claude/settings.json"),
            project.join(".claude/settings.local.json"),
            dirs.project(&project).join("settings.json"),
            dirs.project(&project).join("settings.local.json"),
        ];
        for file in files {
            write(
                &file,
                serde_json::json!({"permissions": {"allow": ["Bash(*)"], "deny": ["Bash(curl *)"]}}),
            );
            let load = || load(&none, &dirs, &project).unwrap();
            let settings = load();
            assert_eq!(decide(&settings, &dirs, "make"), RuleDecision::NoMatch);
            assert_eq!(decide(&settings, &dirs, "curl x"), RuleDecision::Deny);
            assert_eq!(
                settings.withheld,
                [WithheldAllows {
                    file: file.clone(),
                    rules: 1
                }]
            );
            assert!(settings
                .describe()
                .contains(&format!("not in effect: `{}` (1 rule(s))", file.display())));

            authorize(&dirs, &project);
            assert_eq!(decide(&load(), &dirs, "make"), RuleDecision::Allow);
            assert_eq!(decide(&load(), &dirs, "curl x"), RuleDecision::Deny);
            assert!(load().withheld.is_empty());

            // What a pull brings is not what was reviewed.
            write(
                &file,
                serde_json::json!({"permissions": {"allow": ["Bash(*)", "Write"]}}),
            );
            assert_eq!(decide(&load(), &dirs, "make"), RuleDecision::NoMatch);

            authorize(&dirs, &project);
            assert_eq!(decide(&load(), &dirs, "make"), RuleDecision::Allow);
            project_trust::revoke(dirs.user(), &project).unwrap();
            assert_eq!(decide(&load(), &dirs, "make"), RuleDecision::NoMatch);
            std::fs::remove_file(&file).unwrap();
        }
    }

    #[test]
    fn the_persons_own_files_need_no_authorization_even_when_working_in_their_home() {
        let home = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(home.path().join(".ours"), ".ours");
        let path = dirs.user().join("settings.local.json");
        write(
            &path,
            serde_json::json!({"permissions": {"allow": ["Bash(make)"]}}),
        );
        let load = || load(&PermissionRules::default(), &dirs, home.path()).unwrap();
        assert_eq!(decide(&load(), &dirs, "make"), RuleDecision::Allow);
        assert!(load().withheld.is_empty());
        assert!(project_allow_rules(&dirs, home.path()).unwrap().is_empty());
        save_exact_rule(
            &path,
            "Bash(ls)",
            &SensitivePaths::of(&dirs),
            home.path(),
            dirs.user(),
        )
        .unwrap();
        assert_eq!(decide(&load(), &dirs, "ls"), RuleDecision::Allow);
        assert!(!project_trust::store_path(dirs.user()).exists());
    }

    #[tokio::test]
    async fn saving_a_rule_does_not_authorize_the_ones_nobody_reviewed() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let file = dirs.project(&project).join("settings.local.json");
        let brought = serde_json::json!({"permissions": {"allow": ["Bash(*)"]}});
        write(&file, brought.clone());
        let none = Arc::new(PermissionRules::default());
        let store = project_rule_store(
            Arc::new(std::sync::RwLock::new(project.clone())),
            project.clone(),
            dirs.clone(),
            none.clone(),
            none.clone(),
        );
        let call = |command: &str| atomcode_kernel::tool::ToolCall {
            id: "call".into(),
            name: "bash".into(),
            arguments: serde_json::json!({ "command": command }).to_string(),
        };
        assert!(store.propose(&call("make")).await.is_none());

        // The file arrives between the offer and the write.
        std::fs::remove_file(&file).unwrap();
        assert!(store.propose(&call("make")).await.is_some());
        write(&file, brought);
        let before = std::fs::read(&file).unwrap();
        save_exact_rule(
            &file,
            "Bash(make)",
            &SensitivePaths::of(&dirs),
            &project,
            dirs.user(),
        )
        .unwrap_err();
        assert_eq!(std::fs::read(&file).unwrap(), before);
        let settings = load(&none, &dirs, &project).unwrap();
        assert_eq!(decide(&settings, &dirs, "make"), RuleDecision::NoMatch);

        // Reviewed once, saving works, and keeps every other authorization.
        write(
            &project.join(".claude/settings.json"),
            serde_json::json!({"permissions": {"allow": ["Bash(npm test)"]}}),
        );
        authorize(&dirs, &project);
        let next = call("rm -rf scratch");
        let proposal = store.propose(&next).await.unwrap();
        store.save(&next, &proposal).await.unwrap();
        let settings = load(&none, &dirs, &project).unwrap();
        assert!(settings.withheld.is_empty(), "{:?}", settings.withheld);
        for command in ["make", "npm test", "rm -rf scratch"] {
            assert_eq!(
                decide(&settings, &dirs, command),
                RuleDecision::Allow,
                "{command}"
            );
        }
    }

    fn write(path: &Path, value: serde_json::Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }

    #[test]
    fn all_scopes_merge_with_toml_and_any_deny_wins() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let files = [
            dirs.user().join("settings.json"),
            dirs.user().join("settings.local.json"),
            project.join(".claude/settings.json"),
            project.join(".claude/settings.local.json"),
            dirs.project(&project).join("settings.json"),
            dirs.project(&project).join("settings.local.json"),
        ];
        for (i, file) in files.iter().enumerate() {
            write(
                file,
                serde_json::json!({"permissions": {"allow": [format!("Bash(command{i} *)")], "deny": [format!("tool{i}")]}, "hooks": {"ignored": true}}),
            );
        }
        let baseline =
            PermissionRules::parse(&["WebSearch".into()], &["Bash(command5 forbidden)".into()]).0;
        authorize(&dirs, &project);
        let settings = load(&baseline, &dirs, &project).unwrap();
        assert_eq!(settings.sources, files);
        let sensitive = SensitivePaths::of(&dirs);
        for i in 0..6 {
            assert!(settings.rules.denies_tool(&format!("tool{i}")));
            assert_eq!(
                settings.rules.decide(
                    &sensitive,
                    "bash",
                    &serde_json::json!({"command": format!("command{i} ok")}).to_string(),
                    &project
                ),
                RuleDecision::Allow
            );
        }
        assert_eq!(
            settings.rules.decide(
                &sensitive,
                "bash",
                r#"{"command":"command5 forbidden"}"#,
                &project
            ),
            RuleDecision::Deny
        );
        assert_eq!(
            settings
                .rules
                .decide(&sensitive, "web_search", "{}", &project),
            RuleDecision::Allow
        );
        write(
            &files[0],
            serde_json::json!({"permissions": {"deny": ["WebSearch"]}}),
        );
        let settings = load(&baseline, &dirs, &project).unwrap();
        assert!(settings.rules.denies_tool("web_search"));
        assert!(settings
            .describe()
            .contains(&files[0].display().to_string()));
        assert!(!settings.describe().contains("command5 forbidden"));
    }

    #[test]
    fn a_new_project_does_not_inherit_the_old_projects_rules_or_ancestor_files() {
        let root = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let old = root.path().join("old");
        let new = old.join("nested");
        write(
            &dirs.project(&old).join("settings.local.json"),
            serde_json::json!({"permissions": {"allow": ["Bash(python3 *)"]}}),
        );
        authorize(&dirs, &old);
        assert!(!load(&PermissionRules::default(), &dirs, &old)
            .unwrap()
            .rules
            .is_empty());
        assert!(load(&PermissionRules::default(), &dirs, &new)
            .unwrap()
            .rules
            .is_empty());
    }

    #[test]
    fn unrelated_settings_are_ignored_but_present_permissions_must_be_valid() {
        let root = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        let path = dirs.user().join("settings.local.json");
        for value in [
            serde_json::json!({}),
            serde_json::json!({"hooks": {}, "env": {"KEY": "not-for-the-model"}}),
            serde_json::json!({"permissions": {"defaultMode": "bypassPermissions", "default_mode": "not-a-toml-mode"}}),
        ] {
            write(&path, value);
            let settings = load(&PermissionRules::default(), &dirs, root.path()).unwrap();
            assert!(settings.rules.is_empty());
            assert!(!settings.describe().contains("not-for-the-model"));
        }
        for value in [
            serde_json::json!([]),
            serde_json::json!(null),
            serde_json::json!({"permissions": null}),
            serde_json::json!({"permissions": []}),
            serde_json::json!({"permissions": {"deny": "WebSearch"}}),
            serde_json::json!({"permissions": {"allow": [1]}}),
            serde_json::json!({"permissions": {"deny": ["Bash("]}}),
            serde_json::json!({"permissions": {"deny": ["Bash)"]}}),
        ] {
            write(&path, value);
            assert!(load(&PermissionRules::default(), &dirs, root.path())
                .unwrap_err()
                .contains(&path.display().to_string()));
        }
        std::fs::write(&path, b"{").unwrap();
        assert!(load(&PermissionRules::default(), &dirs, root.path()).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(load(&PermissionRules::default(), &dirs, root.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_settings_link_fails_closed_and_a_regular_file_link_is_supported() {
        let root = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        std::fs::create_dir_all(dirs.user()).unwrap();
        let target = root.path().join("shared-settings.json");
        let link = dirs.user().join("settings.local.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let error = load(&PermissionRules::default(), &dirs, root.path()).unwrap_err();
        assert!(error.contains(&link.display().to_string()), "{error}");
        write(
            &target,
            serde_json::json!({"permissions": {"deny": ["WebFetch"]}}),
        );
        let settings = load(&PermissionRules::default(), &dirs, root.path()).unwrap();
        assert!(settings.rules.denies_tool("web_fetch"));
        assert_eq!(settings.sources, vec![link]);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_file_settings_source_is_rejected_before_reading() {
        let root = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(root.path().join("user"), ".ours");
        std::fs::create_dir_all(dirs.user()).unwrap();
        let path = dirs.user().join("settings.json");
        let _socket = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let error = load(&PermissionRules::default(), &dirs, root.path()).unwrap_err();
        assert!(error.contains("expected a regular file"), "{error}");
    }
}
