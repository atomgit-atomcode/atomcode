//! Helpers for downstream registries (skill / commands / hooks) to discover
//! every installed plugin's asset directories in one pass.

use std::path::{Path, PathBuf};

use super::manifest::{load_plugin_manifest, CCHooksMap, PluginManifest};
use super::paths;
use super::state::{load_installed_plugins_file, InstallScope};
use crate::ProductDirs;

#[derive(Debug, Clone)]
pub struct InstalledPluginAssets {
    pub plugin: String,
    pub marketplace: String,
    pub plugin_dir: PathBuf,
    pub manifest: PluginManifest,
    /// Installation scope.
    pub scope: InstallScope,
}

impl InstalledPluginAssets {
    /// Primary skills directory — the first entry from the manifest's
    /// `skills` field, or the default `"skills"` when absent.
    pub fn skills_dir(&self) -> PathBuf {
        self.plugin_dir.join(self.manifest.skills_path())
    }
    /// All skills directories declared in the manifest.
    ///
    /// When `skills` is absent this returns a single default `"skills"`
    /// entry (same as `skills_dir()`). When it is a CC-style array
    /// (`["./skills/foo", "./skills/bar"]`) each entry is resolved
    /// relative to `plugin_dir`, allowing multiple skill directories
    /// to contribute.
    pub fn skills_dirs(&self) -> Vec<PathBuf> {
        self.manifest
            .skills_paths()
            .into_iter()
            .map(|p| self.plugin_dir.join(p))
            .collect()
    }
    pub fn commands_dir(&self) -> PathBuf {
        self.plugin_dir.join(self.manifest.commands_path())
    }
    pub fn hooks_file(&self) -> PathBuf {
        self.plugin_dir.join(self.manifest.hooks_path())
    }
}

/// A single CC hook contributed INLINE by an installed plugin's `plugin.json`, in a
/// neutral (engine-agnostic) shape. Host adapters map this DTO onto
/// `atomcode_capabilities::cc_hooks::HookConfig` before starting CodingRuntime, so
/// the kernel stack does not depend on this crate's manifest types.
#[derive(Debug, Clone)]
pub struct PluginCcHook {
    /// CC PascalCase event name (`PreToolUse`, `UserPromptSubmit`, ...).
    pub event: String,
    /// Optional tool-name matcher for `PreToolUse`/`PostToolUse`.
    pub matcher: Option<String>,
    /// Legacy command text; explicit arguments are kept separate.
    pub command: String,
    pub args: Vec<String>,
    /// CC timeout in SECONDS (the consumer converts to ms; `None` ⇒ its default).
    pub timeout_secs: Option<u64>,
    /// Plugin install dir — exported as `CLAUDE_PLUGIN_ROOT`/`ATOMCODE_PLUGIN_ROOT`.
    pub plugin_root: PathBuf,
}

/// Expand a CC hooks map (`{Event: [{matcher?, hooks:[{type,command,timeout}]}]}`)
/// into neutral `PluginCcHook` specs. Only `type: "command"` specs are kept.
fn expand_cc_hooks(cc_map: &CCHooksMap, plugin_root: &Path) -> Vec<PluginCcHook> {
    let mut out = Vec::new();
    for (event, groups) in cc_map {
        for group in groups {
            for spec in &group.hooks {
                if spec.kind != "command" {
                    continue;
                }
                out.push(PluginCcHook {
                    event: event.clone(),
                    matcher: group.matcher.clone(),
                    command: spec.command.clone(),
                    args: spec.args.clone(),
                    timeout_secs: spec.timeout,
                    plugin_root: plugin_root.to_path_buf(),
                });
            }
        }
    }
    out
}

/// Parse a CC-format hooks file. `None` on missing/malformed (skip, never wedge).
///
/// Accepts two equivalent shapes — the bare event map and the settings-style
/// `{ "hooks": { … } }` wrapper used by `~/.claude/settings.json` and several
/// third-party plugins (e.g. superpowers' `hooks/hooks.json`):
///
/// ```json
/// { "SessionStart": [ { "hooks": [ … ] } ] }
/// ```
/// vs.
/// ```json
/// { "hooks": { "SessionStart": [ { "hooks": [ … ] } ] } }
/// ```
fn load_cc_hooks_file(path: &Path) -> Option<CCHooksMap> {
    let raw = std::fs::read_to_string(path).ok()?;
    if let Ok(map) = serde_json::from_str::<CCHooksMap>(&raw) {
        return Some(map);
    }
    // Wrapped form: `{ "hooks": { … } }`. Deserialize into a helper and unwrap.
    #[derive(serde::Deserialize)]
    struct HooksWrapper {
        hooks: CCHooksMap,
    }
    serde_json::from_str::<HooksWrapper>(&raw)
        .ok()
        .map(|w| w.hooks)
}

/// File-based plugin hooks, drilling the CC default layout: `hooks/hooks.json`
/// (CC convention) then `hooks.json` (legacy flat). First existing+parseable wins.
pub fn plugin_file_cc_hooks(plugin_dir: &Path) -> Vec<PluginCcHook> {
    for rel in ["hooks/hooks.json", "hooks.json"] {
        let path = plugin_dir.join(rel);
        if path.exists() {
            if let Some(map) = load_cc_hooks_file(&path) {
                return expand_cc_hooks(&map, plugin_dir);
            }
        }
    }
    Vec::new()
}

/// Drop duplicate hooks by `(event, matcher, command, args)`, keeping first occurrence —
/// so a plugin declaring the same hook both inline and in a file never double-fires.
/// The matcher key normalizes `None` and `Some("")` to the same empty string so they
/// collapse correctly (matching the hash normalization in `plugin_hook_set_hash`).
fn dedup_hooks(hooks: Vec<PluginCcHook>) -> Vec<PluginCcHook> {
    let mut seen = std::collections::HashSet::new();
    hooks
        .into_iter()
        .filter(|h| {
            seen.insert((
                h.event.clone(),
                h.matcher.clone().unwrap_or_default(),
                h.command.clone(),
                h.args.clone(),
            ))
        })
        .collect()
}

/// Like `plugin_file_cc_hooks` but honors a `plugin.json`-declared custom hooks
/// path (`"hooks": "custom/x.json"`) first, then falls back to the default drill.
fn plugin_file_cc_hooks_for(plugin_dir: &Path, manifest: &PluginManifest) -> Vec<PluginCcHook> {
    if let Some(super::manifest::HooksField::Path(p)) = &manifest.hooks {
        let path = plugin_dir.join(p);
        if path.exists() {
            // Declared path is authoritative when present — do NOT fall back to
            // the default drill if it fails to parse (that would load hooks the
            // plugin never declared under this path).
            return load_cc_hooks_file(&path)
                .map(|m| expand_cc_hooks(&m, plugin_dir))
                .unwrap_or_default();
        }
    }
    plugin_file_cc_hooks(plugin_dir)
}

/// All CC hooks a plugin contributes: inline (`plugin.json` hooks) + file-based
/// (`hooks/hooks.json` / `hooks.json`), deduped by `(event, matcher, command, args)`.
fn plugin_all_cc_hooks(assets: &InstalledPluginAssets) -> Vec<PluginCcHook> {
    let mut hooks = Vec::new();
    if let Some(cc_map) = assets.manifest.inline_cc_hooks() {
        hooks.extend(expand_cc_hooks(cc_map, &assets.plugin_dir));
    }
    hooks.extend(plugin_file_cc_hooks_for(
        &assets.plugin_dir,
        &assets.manifest,
    ));
    dedup_hooks(hooks)
}

/// Flatten every installed plugin's CC hooks (inline + file) — but ONLY for
/// plugins whose current hook-set hash the user has trusted. Untrusted plugins'
/// hooks are withheld (see `installed_plugin_hook_trust_status` for surfacing).
pub fn installed_plugin_cc_hooks(dirs: &ProductDirs) -> Vec<PluginCcHook> {
    let working_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    installed_plugin_cc_hooks_for(dirs, &working_dir)
}

/// The same for the plugins visible from `working_dir`.
pub fn installed_plugin_cc_hooks_for(dirs: &ProductDirs, working_dir: &Path) -> Vec<PluginCcHook> {
    let trust = crate::plugin::hook_trust::load_trust(dirs.user());
    let mut out = Vec::new();
    for assets in iter_installed_plugin_assets_for(dirs, working_dir) {
        let hooks = plugin_all_cc_hooks(&assets);
        if hooks.is_empty() {
            continue;
        }
        let hash = crate::plugin::hook_trust::plugin_hook_set_hash(&hooks);
        let id = crate::plugin::hook_trust::plugin_id(&assets.plugin, &assets.marketplace);
        if hash.starts_with("invalid:") {
            tracing::warn!(plugin = %id, reason = %hash, "Plugin hooks withheld: incompatible configuration; repair script entry points or disable the plugin");
            continue;
        }
        if crate::plugin::hook_trust::is_trusted(&trust, &id, &hash) {
            out.extend(hooks);
        }
    }
    out
}

/// Per-plugin hook trust status for surfacing (install notice / `hooks list` /
/// `plugin trust`). Only plugins that actually ship hooks appear.
#[derive(Debug, Clone)]
pub struct PluginHookTrust {
    pub plugin: String,
    pub marketplace: String,
    /// Installation scope, used to explain otherwise identical installations.
    pub scope: InstallScope,
    pub plugin_id: String,
    pub hook_count: usize,
    pub events: Vec<String>,
    pub hash: String,
    pub trusted: bool,
}

pub fn installed_plugin_hook_trust_status(dirs: &ProductDirs) -> Vec<PluginHookTrust> {
    let trust = crate::plugin::hook_trust::load_trust(dirs.user());
    let mut out = Vec::new();
    for assets in iter_installed_plugin_assets(dirs) {
        let hooks = plugin_all_cc_hooks(&assets);
        if hooks.is_empty() {
            continue;
        }
        let hash = crate::plugin::hook_trust::plugin_hook_set_hash(&hooks);
        let id = crate::plugin::hook_trust::plugin_id(&assets.plugin, &assets.marketplace);
        let mut events: Vec<String> = hooks.iter().map(|h| h.event.clone()).collect();
        events.sort();
        events.dedup();
        out.push(PluginHookTrust {
            trusted: crate::plugin::hook_trust::is_trusted(&trust, &id, &hash),
            plugin: assets.plugin,
            marketplace: assets.marketplace,
            scope: assets.scope,
            plugin_id: id,
            hook_count: hooks.len(),
            events,
            hash,
        });
    }
    out
}

/// Iterate over every installed plugin across all scopes. Returns empty Vec when state file is
/// missing or the plugin home is not configured. Skips entries whose
/// plugin_dir does not exist on disk (keeps reload resilient to deletions).
pub fn iter_installed_plugin_assets(dirs: &ProductDirs) -> Vec<InstalledPluginAssets> {
    let working_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    iter_installed_plugin_assets_for(dirs, &working_dir)
}

/// Iterate over installed plugins visible from `working_dir`.
///
/// User-scoped plugins are global. Project/local plugins are resolved from the
/// supplied directory rather than the process current directory, so a driver
/// can reload capabilities after `/cd` without discovering the wrong project.
pub fn iter_installed_plugin_assets_for(
    dirs: &ProductDirs,
    working_dir: &Path,
) -> Vec<InstalledPluginAssets> {
    let mut result = Vec::new();

    // User scope (global).
    if let Some(state_path) = paths::installed_plugins_file(dirs.user()) {
        if let Ok(state) = load_installed_plugins_file(&state_path) {
            if let Some(plugins_root) = paths::plugins_root(dirs.user()) {
                for e in state.plugins.into_values() {
                    let abs = plugins_root.join(&e.plugin_dir);
                    if !abs.exists() {
                        continue;
                    }
                    let mut manifest = load_plugin_manifest(&abs).unwrap_or_default();
                    // Auto-detect: when no plugin.json was found (manifest is default)
                    // AND the plugin_dir itself contains a SKILL.md, the directory IS
                    // the skill (common with git-subdir installs from CC marketplaces
                    // like claude-plugins-official). Without this, skills_path()
                    // defaults to "skills" and the loader looks for <dir>/skills/ —
                    // which doesn't exist, so the installed skill is silently ignored.
                    if manifest.skills.is_none() && abs.join("SKILL.md").exists() {
                        manifest.skills = Some(super::manifest::PathOrList::One("./".into()));
                    }
                    result.push(InstalledPluginAssets {
                        plugin: e.plugin,
                        marketplace: e.marketplace,
                        plugin_dir: abs,
                        manifest,
                        scope: e.scope,
                    });
                }
            }
        }
    }

    // Project and Local scopes.
    for scope in [InstallScope::Project, InstallScope::Local] {
        // When `working_dir` is the plugin home itself (e.g. running from
        // `$HOME`), the project scope's installed_plugins.json IS the user
        // scope's file — enumerating it again would duplicate every plugin.
        if paths::scope_state_file_aliases_user_scope(dirs, working_dir, &scope) {
            continue;
        }
        if let Some(project_root) = paths::project_plugins_root(dirs, working_dir, &scope) {
            if let Some(state_path) =
                paths::project_installed_plugins_file(dirs, working_dir, &scope)
            {
                if state_path.exists() {
                    if let Ok(state) = load_installed_plugins_file(&state_path) {
                        for e in state.plugins.into_values() {
                            let abs = project_root.join(&e.plugin_dir);
                            // This file came with the repository. What it installs is in
                            // the repository too: a path out of it would pass for the
                            // person's own plugin.
                            let real = |dir: &Path| std::fs::canonicalize(dir).ok();
                            let (Some(dir), Some(root)) = (real(&abs), real(&project_root)) else {
                                continue;
                            };
                            if !dir.starts_with(&root) {
                                continue;
                            }
                            let mut manifest = load_plugin_manifest(&abs).unwrap_or_default();
                            if manifest.skills.is_none() && abs.join("SKILL.md").exists() {
                                manifest.skills =
                                    Some(super::manifest::PathOrList::One("./".into()));
                            }
                            result.push(InstalledPluginAssets {
                                plugin: e.plugin,
                                marketplace: e.marketplace,
                                plugin_dir: abs,
                                manifest,
                                scope: e.scope,
                            });
                        }
                    }
                }
            }
        }
    }

    result
}

/// Plugin skill directories visible from `working_dir`, paired with the
/// namespace used by [`crate::skills::SkillRegistry::load_dir`].
///
/// **`commands/` as well as `skills/`.** A plugin's `commands/*.md` are the
/// also prompt templates — that is already how this build reads
/// `~/.claude/commands` and `<project dir>/commands`
/// ([`crate::skills::SkillRegistry`]'s standard directories), and how the
/// plugins were written for the front end that came before. Reading only
/// `skills/` meant a plugin whose whole contribution was a `commands/` folder
/// installed cleanly, reported its files, and contributed nothing that could
/// be run.
/// A same-named SKILL.md is retained for /skills and model invocation; the
/// flat command is kept separately for direct /name invocation.
pub fn installed_plugin_skill_dirs(
    dirs: &ProductDirs,
    working_dir: &Path,
) -> Vec<crate::skills::TemplateDirectory> {
    let mut out = Vec::new();
    for assets in iter_installed_plugin_assets_for(dirs, working_dir) {
        for (dir, kind) in
            std::iter::once((assets.commands_dir(), crate::skills::TemplateKind::Command)).chain(
                assets
                    .skills_dirs()
                    .into_iter()
                    .map(|dir| (dir, crate::skills::TemplateKind::Skill)),
            )
        {
            // A plugin may name the same folder twice (`skills = "commands"`),
            // and loading it twice would make every skill in it ambiguous
            // against itself.
            if dir.exists()
                && !out
                    .iter()
                    .any(|(had, _, _): &crate::skills::TemplateDirectory| had == &dir)
            {
                out.push((dir, assets.plugin.clone(), kind));
            }
        }
    }
    out
}

/// Reload standard skills and then overlay installed-plugin skills.
///
/// This composition lives in the plugin integration layer so
/// [`crate::skills::SkillRegistry`] remains source-neutral.
pub fn reload_skill_registry(
    registry: &mut crate::skills::SkillRegistry,
    dirs: &ProductDirs,
    working_dir: &Path,
) -> Vec<String> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let warnings = registry.reload(crate::skills::SkillRoots {
        home: &home,
        project: working_dir,
        dirs,
    });
    for (dir, namespace, kind) in installed_plugin_skill_dirs(dirs, working_dir) {
        registry.load_template_dir(&dir, Some(&namespace), kind);
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::installer::install;
    use crate::plugin::marketplace::add_marketplace;
    use crate::plugin::test_support::isolated_home;
    use std::path::PathBuf;
    use std::process::Command;

    #[test]
    fn planning_hooks_keep_literal_args_and_distinct_actions() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("hooks")).unwrap();
        std::fs::write(root.path().join("hooks/claude-hook.sh"), "exit 0\n").unwrap();
        std::fs::write(root.path().join("hooks/hooks.json"), r#"{
            "hooks": {"SessionStart": [{"hooks": [
                {"command":"sh", "args":["${CLAUDE_PLUGIN_ROOT}/hooks/claude-hook.sh", "session-start"]},
                {"command":"sh", "args":["${CLAUDE_PLUGIN_ROOT}/hooks/claude-hook.sh", "resume"]},
                {"command":"sh", "args":["${CLAUDE_PLUGIN_ROOT}/hooks/claude-hook.sh", "session-start"]}
            ]}]}
        }"#).unwrap();
        let hooks = dedup_hooks(plugin_file_cc_hooks(root.path()));
        assert_eq!(hooks.len(), 2);
        assert_eq!(hooks[0].command, "sh");
        assert_eq!(
            hooks[0].args,
            [
                "${CLAUDE_PLUGIN_ROOT}/hooks/claude-hook.sh",
                "session-start"
            ]
        );
        assert_eq!(hooks[1].args[1], "resume");
        #[cfg(all(feature = "cc-hooks", unix))]
        for hook in &hooks {
            crate::cc_hooks::validate_plugin_hook(hook).unwrap();
        }
    }

    #[test]
    fn file_cc_hooks_parses_cc_schema_from_hooks_subdir() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("hooks")).unwrap();
        std::fs::write(
            dir.join("hooks/hooks.json"),
            r#"{"SessionStart":[{"hooks":[{"type":"command","command":"echo hi"}]}]}"#,
        )
        .unwrap();
        let hooks = plugin_file_cc_hooks(dir);
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].event, "SessionStart");
        assert_eq!(hooks[0].command, "echo hi");
        assert_eq!(hooks[0].plugin_root, dir);
    }

    #[test]
    fn file_cc_hooks_falls_back_to_root_hooks_json() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("hooks.json"),
            r#"{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"c"}]}]}"#,
        )
        .unwrap();
        let hooks = plugin_file_cc_hooks(tmp.path());
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].event, "PreToolUse");
        assert_eq!(hooks[0].matcher.as_deref(), Some("Bash"));
    }

    #[test]
    fn file_cc_hooks_parses_wrapped_settings_format() {
        // Claude Code settings.json / superpowers style: outer `{ "hooks": { … } }`.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("hooks")).unwrap();
        std::fs::write(
            dir.join("hooks/hooks.json"),
            r#"{"hooks":{"SessionStart":[{"matcher":"startup|clear|compact","hooks":[{"type":"command","command":"echo wrapped","shell":"bash","async":false}]}]}}"#,
        )
        .unwrap();
        let hooks = plugin_file_cc_hooks(dir);
        assert_eq!(hooks.len(), 1, "wrapped hooks must be parsed");
        assert_eq!(hooks[0].event, "SessionStart");
        assert_eq!(hooks[0].command, "echo wrapped");
        assert_eq!(hooks[0].matcher.as_deref(), Some("startup|clear|compact"));
    }

    #[test]
    fn file_cc_hooks_none_when_absent_or_malformed() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(plugin_file_cc_hooks(tmp.path()).is_empty());
        std::fs::create_dir_all(tmp.path().join("hooks")).unwrap();
        std::fs::write(tmp.path().join("hooks/hooks.json"), "{ not json").unwrap();
        assert!(plugin_file_cc_hooks(tmp.path()).is_empty());
    }

    #[test]
    fn dedup_hooks_drops_identical_event_matcher_command() {
        let mk = |c: &str| PluginCcHook {
            event: "SessionStart".into(),
            matcher: None,
            command: c.into(),
            timeout_secs: None,
            args: Vec::new(),
            plugin_root: PathBuf::from("/x"),
        };
        let out = dedup_hooks(vec![mk("a"), mk("a"), mk("b")]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].command, "a");
        assert_eq!(out[1].command, "b");
    }

    #[test]
    fn custom_hooks_path_malformed_does_not_fall_back_to_default() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("cfg")).unwrap();
        std::fs::write(dir.join("cfg/h.json"), "{ not json").unwrap();
        std::fs::create_dir_all(dir.join("hooks")).unwrap();
        std::fs::write(
            dir.join("hooks/hooks.json"),
            r#"{"SessionStart":[{"hooks":[{"type":"command","command":"echo default"}]}]}"#,
        )
        .unwrap();
        let manifest: crate::plugin::manifest::PluginManifest =
            serde_json::from_str(r#"{"name":"p","hooks":"cfg/h.json"}"#).unwrap();
        let hooks = plugin_file_cc_hooks_for(dir, &manifest);
        assert!(
            hooks.is_empty(),
            "malformed declared path must not fall back to default drill"
        );
    }

    #[test]
    fn dedup_collapses_none_and_empty_matcher() {
        let mk = |m: Option<&str>| PluginCcHook {
            event: "SessionStart".into(),
            matcher: m.map(|s| s.into()),
            command: "c".into(),
            timeout_secs: None,
            args: Vec::new(),
            plugin_root: std::path::PathBuf::from("/x"),
        };
        let out = dedup_hooks(vec![mk(None), mk(Some(""))]);
        assert_eq!(out.len(), 1);
    }

    fn make_repo(name: &str) -> PathBuf {
        let work = tempfile::tempdir().unwrap().keep();
        let repo = work.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "t@t"])
            .current_dir(&repo)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(&repo)
            .status()
            .unwrap();
        std::fs::create_dir_all(repo.join("skills/foo")).unwrap();
        std::fs::write(
            repo.join("skills/foo/SKILL.md"),
            "---\nname: foo\ndescription: f\n---\nbody",
        )
        .unwrap();
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(&repo)
            .status()
            .unwrap();
        Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(&repo)
            .status()
            .unwrap();
        repo
    }

    #[test]
    #[serial_test::serial]
    fn iter_yields_installed() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let repo = make_repo("p");
        add_marketplace(&dirs, &format!("file://{}", repo.display())).unwrap();
        install(&dirs, "p", "p", InstallScope::User).unwrap();
        let assets = iter_installed_plugin_assets(&dirs);
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0].plugin, "p");
        assert!(assets[0].skills_dir().exists());
        assert_eq!(assets[0].scope, InstallScope::User);
    }

    #[test]
    #[serial_test::serial]
    fn cc_hooks_filtered_by_trust() {
        let _home = crate::plugin::test_support::isolated_home();
        let dirs = _home.dirs();
        // repo with a CC file-based SessionStart hook
        let work = tempfile::tempdir().unwrap().keep();
        let repo = work.join("hp");
        std::fs::create_dir_all(repo.join("hooks")).unwrap();
        std::fs::write(repo.join("echo"), "").unwrap();
        std::fs::write(
            repo.join("hooks/hooks.json"),
            r#"{"SessionStart":[{"hooks":[{"type":"command","command":"echo hi"}]}]}"#,
        )
        .unwrap();
        for a in [["init", "-q"].as_slice()] {
            std::process::Command::new("git")
                .args(a)
                .current_dir(&repo)
                .status()
                .unwrap();
        }
        std::process::Command::new("git")
            .args(["config", "user.email", "t@t"])
            .current_dir(&repo)
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "t"])
            .current_dir(&repo)
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["add", "-A"])
            .current_dir(&repo)
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-q", "-m", "i"])
            .current_dir(&repo)
            .status()
            .unwrap();
        crate::plugin::marketplace::add_marketplace(&dirs, &format!("file://{}", repo.display()))
            .unwrap();
        crate::plugin::installer::install(&dirs, "hp", "hp", InstallScope::User).unwrap();

        // Untrusted by default → no hooks loaded, but status reports it.
        assert!(installed_plugin_cc_hooks(&dirs).is_empty());
        let status = installed_plugin_hook_trust_status(&dirs);
        let e = status
            .iter()
            .find(|s| s.plugin == "hp")
            .expect("status entry");
        assert_eq!(e.hook_count, 1);
        assert!(!e.trusted);
        assert_eq!(e.events, vec!["SessionStart".to_string()]);

        // Trust → hooks load.
        crate::plugin::hook_trust::trust(dirs.user(), &e.plugin_id, &e.hash).unwrap();
        assert_eq!(installed_plugin_cc_hooks(&dirs).len(), 1);
    }

    #[test]
    #[serial_test::serial]
    fn migration_never_grants_content_trust_without_user_authorization() {
        use crate::plugin::hook_trust::ensure_migrated;
        let _home = crate::plugin::test_support::isolated_home();
        let dirs = _home.dirs();
        // helper: a git repo shipping a file-based SessionStart hook
        let mk_hook_repo = |name: &str, cmd: &str| {
            let work = tempfile::tempdir().unwrap().keep();
            let repo = work.join(name);
            std::fs::create_dir_all(repo.join("hooks")).unwrap();
            std::fs::write(repo.join("echo"), "").unwrap();
            std::fs::write(
                repo.join("hooks/hooks.json"),
                format!(
                    r#"{{"SessionStart":[{{"hooks":[{{"type":"command","command":"{cmd}"}}]}}]}}"#
                ),
            )
            .unwrap();
            for args in [
                ["init", "-q"].as_slice(),
                &["config", "user.email", "t@t"],
                &["config", "user.name", "t"],
                &["add", "-A"],
                &["commit", "-q", "-m", "i"],
            ] {
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .unwrap();
            }
            repo
        };
        // Existing plugin installed BEFORE migration.
        let repo1 = mk_hook_repo("hp1", "echo one");
        crate::plugin::marketplace::add_marketplace(&dirs, &format!("file://{}", repo1.display()))
            .unwrap();
        crate::plugin::installer::install(&dirs, "hp1", "hp1", InstallScope::User).unwrap();
        assert!(
            installed_plugin_cc_hooks(&dirs).is_empty(),
            "untrusted before migration"
        );

        // The migration boundary must not grant new content authorization.
        ensure_migrated(&dirs);
        assert_eq!(
            installed_plugin_cc_hooks(&dirs).len(),
            0,
            "existing plugins require explicit content authorization"
        );

        // A NEW plugin installed AFTER migration stays untrusted (marker set).
        let repo2 = mk_hook_repo("hp2", "echo two");
        crate::plugin::marketplace::add_marketplace(&dirs, &format!("file://{}", repo2.display()))
            .unwrap();
        crate::plugin::installer::install(&dirs, "hp2", "hp2", InstallScope::User).unwrap();
        ensure_migrated(&dirs); // idempotent no-op (marker exists)
        let loaded = installed_plugin_cc_hooks(&dirs);
        assert_eq!(
            loaded.len(),
            0,
            "new post-migration plugin NOT auto-trusted"
        );
        assert!(loaded.iter().all(|h| h.command == "echo one"));
    }

    #[test]
    #[serial_test::serial]
    fn custom_hooks_path_from_manifest_is_honored() {
        let _home = crate::plugin::test_support::isolated_home();
        let dirs = _home.dirs();
        let work = tempfile::tempdir().unwrap().keep();
        let repo = work.join("cp");
        std::fs::create_dir_all(repo.join("cfg")).unwrap();
        std::fs::write(repo.join("echo"), "").unwrap();
        std::fs::write(
            repo.join("plugin.json"),
            r#"{"name":"cp","hooks":"cfg/h.json"}"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("cfg/h.json"),
            r#"{"SessionStart":[{"hooks":[{"type":"command","command":"echo custom"}]}]}"#,
        )
        .unwrap();
        for args in [
            ["init", "-q"].as_slice(),
            &["config", "user.email", "t@t"],
            &["config", "user.name", "t"],
            &["add", "-A"],
            &["commit", "-q", "-m", "i"],
        ] {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap();
        }
        crate::plugin::marketplace::add_marketplace(&dirs, &format!("file://{}", repo.display()))
            .unwrap();
        crate::plugin::installer::install(&dirs, "cp", "cp", InstallScope::User).unwrap();
        let status = installed_plugin_hook_trust_status(&dirs);
        let e = status.iter().find(|s| s.plugin == "cp").expect("has hooks");
        crate::plugin::hook_trust::trust(dirs.user(), &e.plugin_id, &e.hash).unwrap();
        let loaded = installed_plugin_cc_hooks(&dirs);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].command, "echo custom");
    }

    /// Debug test: dump the real-world installed plugins + skill loading.
    #[test]
    fn debug_real_world_plugins() {
        let dirs = crate::product_dirs::test_dirs();
        let assets = iter_installed_plugin_assets(&dirs);
        eprintln!("=== DEBUG: {} installed plugin assets ===", assets.len());
        for a in &assets {
            eprintln!(
                "  plugin={} marketplace={} plugin_dir={:?} skills_path={:?} skills_dirs={:?}",
                a.plugin,
                a.marketplace,
                a.plugin_dir,
                a.manifest.skills_path(),
                a.skills_dirs()
            );
            for sd in a.skills_dirs() {
                eprintln!("    skills_dir {:?} exists={}", sd, sd.exists());
                if sd.is_dir() {
                    for entry in std::fs::read_dir(&sd).unwrap().flatten() {
                        let p = entry.path();
                        let name = p.file_name().unwrap().to_string_lossy();
                        let is_dir = p.is_dir();
                        let has_skill_md = p.join("SKILL.md").exists();
                        eprintln!(
                            "      {} is_dir={} has_skill_md={}",
                            name, is_dir, has_skill_md
                        );
                        if is_dir && has_skill_md {
                            let content = std::fs::read_to_string(p.join("SKILL.md")).unwrap();
                            eprintln!(
                                "        SKILL.md first 100 chars: {:?}",
                                &content.chars().take(100).collect::<String>()
                            );
                            // Try parsing just this one skill
                            let tmp_reg = crate::skills::SkillRegistry::new();
                            tmp_reg.load_dir(&sd, Some("__test__"));
                        }
                    }
                }
            }
        }
        let reg = crate::skills::SkillRegistry::new();
        reg.load_dir(std::path::Path::new("/tmp"), None);
        let skills = reg.list();
        eprintln!("=== DEBUG: {} skills loaded ===", skills.len());
        for (name, description) in &skills {
            eprintln!(
                "  SKILL: {} - {}",
                name,
                description.chars().take(60).collect::<String>()
            );
        }
    }

    #[test]
    #[serial_test::serial]
    fn plugin_skill_dirs_use_the_supplied_project_directory() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let scope = InstallScope::Project;
        let project_root = paths::project_plugins_root(&dirs, project.path(), &scope).unwrap();
        let plugin_dir = project_root.join("installed/mp/probe");
        std::fs::create_dir_all(plugin_dir.join("skills/check")).unwrap();
        std::fs::write(
            plugin_dir.join("skills/check/SKILL.md"),
            "---\nname: check\ndescription: project probe\n---\nbody\n",
        )
        .unwrap();

        let mut state = super::super::state::InstalledPluginsFile::default();
        state.plugins.insert(
            super::super::state::plugin_id("probe", "mp"),
            super::super::state::InstalledPluginEntry {
                marketplace: "mp".into(),
                plugin: "probe".into(),
                plugin_dir: "installed/mp/probe".into(),
                installed_at: "now".into(),
                scope: scope.clone(),
            },
        );
        let state_path =
            paths::project_installed_plugins_file(&dirs, project.path(), &scope).unwrap();
        super::super::state::save_installed_plugins_file(&state_path, &state).unwrap();

        let skill_dirs = installed_plugin_skill_dirs(&dirs, project.path());
        assert_eq!(
            skill_dirs,
            vec![(
                plugin_dir.join("skills"),
                "probe".into(),
                crate::skills::TemplateKind::Skill
            )]
        );
        let mut registry = crate::skills::SkillRegistry::new();
        assert!(reload_skill_registry(&mut registry, &dirs, project.path()).is_empty());
        assert!(
            registry.get("probe:check").is_some(),
            "production reload composition omitted the project plugin skill"
        );
        assert!(
            installed_plugin_skill_dirs(&dirs, other.path()).is_empty(),
            "project plugin leaked into a different working directory"
        );

        // A repository that names a directory outside itself: its skills would count as
        // the person's own.
        let outside = other.path().join("probe");
        std::fs::create_dir_all(outside.join("skills")).unwrap();
        let entry = state.plugins.values_mut().next().unwrap();
        entry.plugin_dir = outside.to_string_lossy().into_owned();
        super::super::state::save_installed_plugins_file(&state_path, &state).unwrap();
        assert!(installed_plugin_skill_dirs(&dirs, project.path()).is_empty());
    }

    #[test]
    #[serial_test::serial]
    fn iter_assets_dedup_when_working_dir_is_home() {
        let _home = isolated_home();
        // 用户树是 <home>/.ours；cwd == <home> 时 project scope 与 user scope
        // 指向同一 installed_plugins.json（复现真实 `cd ~` 场景）。
        let home_dir = _home.path().join("home");
        let dirs = crate::ProductDirs::new(home_dir.join(".ours"), ".ours");

        // 构造 user scope 安装记录 + 真实插件目录。
        let plugins_root = paths::plugins_root(dirs.user()).unwrap();
        let plugin_dir = plugins_root.join("installed/mp/probe");
        std::fs::create_dir_all(plugin_dir.join("skills/check")).unwrap();
        std::fs::write(
            plugin_dir.join("skills/check/SKILL.md"),
            "---\nname: check\ndescription: probe\n---\nbody\n",
        )
        .unwrap();
        let mut state = super::super::state::InstalledPluginsFile::default();
        state.plugins.insert(
            super::super::state::plugin_id("probe", "mp"),
            super::super::state::InstalledPluginEntry {
                marketplace: "mp".into(),
                plugin: "probe".into(),
                plugin_dir: "installed/mp/probe".into(),
                installed_at: "now".into(),
                scope: InstallScope::User,
            },
        );
        let state_path = paths::installed_plugins_file(dirs.user()).unwrap();
        super::super::state::save_installed_plugins_file(&state_path, &state).unwrap();

        // 修复前：home 目录下 user + project scope 读同一文件，插件被枚举两次；
        // 修复后只应出现一次。
        let assets = iter_installed_plugin_assets_for(&dirs, &home_dir);
        assert_eq!(
            assets.len(),
            1,
            "cwd == ATOMCODE_HOME 父目录时不得重复枚举 user 插件"
        );
        assert_eq!(assets[0].plugin, "probe");
        assert_eq!(assets[0].scope, InstallScope::User);

        // 其他工作目录不受影响，同样只枚举一次。
        let other = _home.path().join("projects/other");
        let assets2 = iter_installed_plugin_assets_for(&dirs, &other);
        assert_eq!(assets2.len(), 1);
        assert_eq!(assets2[0].plugin, "probe");
    }

    /// A plugin's `commands/` counts, the same as its `skills/`.
    ///
    /// Both contribute templates in this build: `~/.claude/commands` and
    /// `<project>/.atomcode/commands` are already standard skill directories,
    /// and plugins were written for a front end that read theirs. Only the
    /// plugin path was left out — so a plugin whose whole contribution is a
    /// `commands/` folder installed cleanly, listed its files, and contributed
    /// nothing anyone could run.
    #[test]
    #[serial_test::serial]
    fn a_plugin_that_ships_commands_contributes_them_like_skills() {
        let _home = isolated_home();
        let dirs = _home.dirs();
        let plugins_root = paths::plugins_root(dirs.user()).unwrap();
        let plugin_dir = plugins_root.join("installed/mp/pair");
        for (folder, name) in [("skills", "check"), ("actions", "tidy")] {
            std::fs::create_dir_all(plugin_dir.join(folder)).unwrap();
            std::fs::write(
                plugin_dir.join(folder).join(format!("{name}.md")),
                format!("---\nname: {name}\ndescription: the {name} one\n---\nbody\n"),
            )
            .unwrap();
        }
        std::fs::create_dir_all(plugin_dir.join("skills/tidy")).unwrap();
        std::fs::write(
            plugin_dir.join("skills/tidy/SKILL.md"),
            "---\ndescription: tidy skill\n---\nSKILL BODY",
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("plugin.json"),
            r#"{"name":"pair","commands":"actions"}"#,
        )
        .unwrap();
        // A second plugin that points `skills` **at** its commands folder — a
        // legal manifest, and the one shape where the two lists overlap.
        let twice_dir = plugins_root.join("installed/mp/twice");
        std::fs::create_dir_all(twice_dir.join("commands")).unwrap();
        std::fs::write(
            twice_dir.join("commands/only.md"),
            "---\nname: only\ndescription: the only one\n---\nbody\n",
        )
        .unwrap();
        std::fs::write(
            twice_dir.join("plugin.json"),
            r#"{"name":"twice","skills":"commands"}"#,
        )
        .unwrap();

        let mut state = super::super::state::InstalledPluginsFile::default();
        for name in ["pair", "twice"] {
            state.plugins.insert(
                super::super::state::plugin_id(name, "mp"),
                super::super::state::InstalledPluginEntry {
                    marketplace: "mp".into(),
                    plugin: name.into(),
                    plugin_dir: format!("installed/mp/{name}"),
                    installed_at: "now".into(),
                    scope: InstallScope::User,
                },
            );
        }
        let state_path = paths::installed_plugins_file(dirs.user()).unwrap();
        super::super::state::save_installed_plugins_file(&state_path, &state).unwrap();

        let mut registry = crate::skills::SkillRegistry::new();
        reload_skill_registry(&mut registry, &dirs, &_home.path().join("projects/any"));
        assert_eq!(
            registry.get("pair:check").unwrap().description,
            "the check one"
        );
        assert!(registry.get("twice:only").is_none());
        assert!(registry
            .slash_commands()
            .iter()
            .any(|command| command.name == "twice:only"));
        assert_eq!(registry.get("pair:tidy").unwrap().template, "SKILL BODY");
        assert_eq!(registry.get("pair:tidy").unwrap().description, "tidy skill");
        assert!(registry.slash_commands().iter().any(|command| {
            command.name == "pair:tidy" && command.description == "the tidy one"
        }));
        let dirs = installed_plugin_skill_dirs(&dirs, &_home.path().join("projects/any"));
        let of = |plugin: &str| -> Vec<String> {
            dirs.iter()
                .filter(|(_, ns, _)| ns == plugin)
                .map(|(dir, _, _)| dir.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        let pair = of("pair");
        assert!(pair.contains(&"skills".to_string()), "{pair:?}");
        assert!(
            pair.contains(&"actions".to_string()),
            "a custom commands folder keeps its command role: {pair:?}"
        );
        // A folder named twice is listed once: loading it twice would make
        // every skill in it ambiguous against itself.
        assert_eq!(
            of("twice"),
            vec!["commands".to_string()],
            "a manifest pointing `skills` at `commands` still contributes it once"
        );
    }
}
