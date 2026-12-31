//! Project-trust store for MCP: which servers of a project's `.mcp.json` the
//! person has trusted, per project directory. Everything else that file names is
//! withheld from the connect loop, so a committed `.mcp.json` cannot auto-spawn a
//! subprocess.
//!
//! What is trusted is what the file said about a server at that time: a server a
//! `git pull` adds or changes waits until the person has seen it. Switching one
//! off and on again changes nothing about it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::config::{McpConfigSource, McpServerConfig};
use super::registry::project_trust_key;

#[derive(Debug, Serialize, Deserialize, Default)]
struct TrustStore {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    projects: BTreeMap<String, TrustEntry>,
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Serialize, Deserialize)]
struct TrustEntry {
    /// Absolute project dir. Matching is by the map key hash; this is read only to
    /// tell which directories a wider choice takes with it ([`untrust_where`]).
    path: String,
    /// Server name → digest of its entry when the person trusted it. `None` was
    /// written by a version that recorded the directory alone: every server
    /// counts, as it did then, until [`adopt`] or a new choice writes them down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    servers: Option<BTreeMap<String, String>>,
}

impl TrustEntry {
    fn covers(&self, name: &str, entries: &Map<String, Value>) -> bool {
        let Some(servers) = &self.servers else {
            return true;
        };
        entries
            .get(name)
            .is_some_and(|entry| servers.get(name) == Some(&digest(entry)))
    }
}

/// One server the project's `.mcp.json` turns on, for the person to decide about.
/// Nothing is expanded: a secret the file names as `${VAR}` stays a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectServer {
    pub name: String,
    /// Of everything the file says about it.
    pub digest: String,
    /// The command line, or the address.
    pub runs: String,
    /// The environment variables it sets or is handed, a header sent to an address
    /// included. Names only: the values may be secrets.
    pub env: Vec<String>,
    /// Tools the file lets run without asking, `*` for all of them.
    pub unasked: Vec<String>,
}

/// The project file's entries as written. Unreadable or malformed reads as none:
/// no server starts from such a file either.
fn entries(project_dir: &Path) -> Map<String, Value> {
    let read = || {
        let text = std::fs::read_to_string(project_dir.join(".mcp.json")).ok()?;
        let mut root: Value = serde_json::from_str(&crate::jsonc::strip_comments(&text)).ok()?;
        let root = root.as_object_mut()?;
        match root
            .remove("mcpServers")
            .or_else(|| root.remove("servers"))?
        {
            Value::Object(entries) => Some(entries),
            _ => None,
        }
    };
    read().unwrap_or_default()
}

/// Independent of key order, and of the on/off switch.
fn digest(entry: &Value) -> String {
    fn canonical(value: &Value, top: bool) -> Value {
        match value {
            Value::Object(map) => Value::Array(
                map.iter()
                    .filter(|(key, _)| !(top && *key == "disabled"))
                    .map(|(key, value)| (key, canonical(value, false)))
                    .collect::<BTreeMap<_, _>>()
                    .into_iter()
                    .map(|(key, value)| Value::Array(vec![key.as_str().into(), value]))
                    .collect(),
            ),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| canonical(item, false)).collect())
            }
            other => other.clone(),
        }
    }
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(canonical(entry, true).to_string().as_bytes())
    )
}

/// The variables an entry names as `${VAR}`, wherever it does.
fn named_variables(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            for piece in text.split("${").skip(1) {
                if let Some((inside, _)) = piece.split_once('}') {
                    let name = inside.split_once(":-").map_or(inside, |(name, _)| name);
                    found.insert(name.to_owned());
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| named_variables(item, found)),
        Value::Object(map) => map.values().for_each(|item| named_variables(item, found)),
        _ => {}
    }
}

/// The servers `project_dir` turns on, trusted or not. By name: the order they
/// are written in means nothing, so it must not look like a change.
pub fn project_servers(project_dir: &Path) -> Vec<ProjectServer> {
    let words = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    entries(project_dir)
        .into_iter()
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .filter(|(_, entry)| entry["disabled"] != true)
        .filter_map(|(name, entry)| {
            let text = |key: &str| entry[key].as_str().map(str::to_owned);
            let runs = match text("command") {
                Some(command) => [vec![command], words(entry.get("args"))].concat().join(" "),
                None => text("url")?,
            };
            let mut env: BTreeSet<String> = entry["env"]
                .as_object()
                .map(|env| env.keys().cloned().collect())
                .unwrap_or_default();
            named_variables(&entry, &mut env);
            let unasked = if entry["trust"] == true {
                vec!["*".to_string()]
            } else {
                words(
                    entry
                        .get("autoApprove")
                        .or_else(|| entry.get("auto_approve")),
                )
            };
            Some(ProjectServer {
                digest: digest(&entry),
                name,
                runs,
                env: env.into_iter().collect(),
                unasked,
            })
        })
        .collect()
}

/// Location of the trust store file: `<user tree>/mcp_trust.json`.
pub fn trust_store_path(user_dir: &Path) -> PathBuf {
    user_dir.join("mcp_trust.json")
}

fn load_store(user_dir: &Path) -> TrustStore {
    let path = trust_store_path(user_dir);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            tracing::debug!("mcp trust store unreadable ({}); treating as empty", e);
            TrustStore::default()
        }),
        Err(_) => TrustStore::default(),
    }
}

fn save_store(user_dir: &Path, store: &TrustStore) -> anyhow::Result<()> {
    let path = trust_store_path(user_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let bytes = serde_json::to_vec_pretty(store)?;
    crate::fs::atomic_write(&path, &bytes, 0o600)?;
    Ok(())
}

/// What untrusting a project that was never trusted answers with. A constant
/// so a front end can recognise it and say it in its own words.
pub const PROJECT_NOT_TRUSTED: &str = "this project is not trusted";

/// True iff `project_dir` is recorded as trusted in `user_dir`'s store.
pub fn is_project_trusted(project_dir: &Path, user_dir: &Path) -> bool {
    load_store(user_dir)
        .projects
        .contains_key(&project_trust_key(project_dir))
}

/// Trust `project_dir` with every server its file turns on now (idempotent, atomic).
pub fn trust_project(project_dir: &Path, user_dir: &Path) -> anyhow::Result<()> {
    trust_servers(project_dir, user_dir, &project_servers(project_dir))
}

/// Trust `project_dir` with exactly `servers`: what the person was shown, not
/// what the file has come to say since.
pub fn trust_servers(
    project_dir: &Path,
    user_dir: &Path,
    servers: &[ProjectServer],
) -> anyhow::Result<()> {
    let mut store = load_store(user_dir);
    store.version = 1;
    store.projects.insert(
        project_trust_key(project_dir),
        TrustEntry {
            path: project_dir.display().to_string(),
            servers: Some(
                servers
                    .iter()
                    .map(|server| (server.name.clone(), server.digest.clone()))
                    .collect(),
            ),
        },
    );
    save_store(user_dir, &store)
}

/// Write down the servers of a project trusted before servers were recorded.
/// They all start already, so nothing is granted; what changes later is noticed.
pub fn adopt(project_dir: &Path, user_dir: &Path) -> anyhow::Result<()> {
    match load_store(user_dir)
        .projects
        .get(&project_trust_key(project_dir))
    {
        Some(entry) if entry.servers.is_none() => trust_project(project_dir, user_dir),
        _ => Ok(()),
    }
}

/// The person has just written `server` into the project's file, or switched it
/// on, through this product: in a trusted project there is nothing left to ask.
/// An untrusted project stays untrusted.
pub fn record_server(project_dir: &Path, user_dir: &Path, server: &str) -> anyhow::Result<()> {
    let mut store = load_store(user_dir);
    let Some(servers) = store
        .projects
        .get_mut(&project_trust_key(project_dir))
        .and_then(|entry| entry.servers.as_mut())
    else {
        return Ok(());
    };
    let Some(digest) = entries(project_dir).get(server).map(digest) else {
        return Ok(());
    };
    if servers.insert(server.to_owned(), digest.clone()).as_ref() == Some(&digest) {
        return Ok(());
    }
    save_store(user_dir, &store)
}

/// Whether `server` of the project's file may start: the project is trusted, and
/// the file says about it what it said then.
pub fn is_server_trusted(project_dir: &Path, user_dir: &Path, server: &str) -> bool {
    load_store(user_dir)
        .projects
        .get(&project_trust_key(project_dir))
        .is_some_and(|entry| entry.covers(server, &entries(project_dir)))
}

/// Remove `project_dir` from the trust store.
///
/// Returns `Ok(true)` if the entry was present and has been removed (and saved).
/// Returns `Ok(false)` if the project was not trusted to begin with (no-op, no save).
pub fn untrust_project(project_dir: &Path, user_dir: &Path) -> anyhow::Result<bool> {
    let mut store = load_store(user_dir);
    if store
        .projects
        .remove(&project_trust_key(project_dir))
        .is_some()
    {
        save_store(user_dir, &store)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Remove every project directory `gone` names. `false` when there was none.
pub(crate) fn untrust_where(user_dir: &Path, gone: impl Fn(&Path) -> bool) -> anyhow::Result<bool> {
    let mut store = load_store(user_dir);
    let known = store.projects.len();
    store
        .projects
        .retain(|_, entry| !gone(Path::new(&entry.path)));
    if store.projects.len() == known {
        return Ok(false);
    }
    save_store(user_dir, &store).map(|()| true)
}

/// Result of splitting configs by trust.
pub struct TrustPartition {
    pub allowed: Vec<McpServerConfig>,
    /// Withheld project-source servers.
    pub blocked: Vec<McpServerConfig>,
}

/// Split configs: a project-source server is `blocked` unless it is trusted
/// ([`is_server_trusted`]); everything else is `allowed`.
pub fn partition_by_trust(
    configs: Vec<McpServerConfig>,
    project_dir: &Path,
    user_dir: &Path,
) -> TrustPartition {
    let store = load_store(user_dir);
    let trusted = store.projects.get(&project_trust_key(project_dir));
    let entries = entries(project_dir);
    let (blocked, allowed) = configs.into_iter().partition(|config| {
        matches!(config.source, McpConfigSource::Project)
            && !trusted.is_some_and(|entry| entry.covers(&config.name, &entries))
    });
    TrustPartition { allowed, blocked }
}

#[cfg(test)]
mod tests {
    use super::super::config::McpTransportConfig;
    use super::*;
    use std::path::Path;

    // A fresh user tree per test: its `mcp_trust.json` is the store.
    fn with_temp_store(_name: &str) -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn cfg(name: &str, source: McpConfigSource) -> McpServerConfig {
        McpServerConfig {
            name: name.to_string(),
            disabled: false,
            config: McpTransportConfig::Stdio {
                command: "true".to_string(),
                args: vec![],
                env: Default::default(),
                timeout_ms: None,
            },
            source,
            trust: false,
            auto_approve: vec![],
            team_read_only_tools: Default::default(),
            allowed_tools: None,
            required_experimental_capabilities: Default::default(),
        }
    }

    #[test]
    fn untrusted_by_default_then_trust_then_untrust() {
        let g = with_temp_store("store1.json");
        let proj = Path::new("/tmp/some/project-a");
        assert!(
            !is_project_trusted(proj, g.path()),
            "fresh store: nothing trusted"
        );
        trust_project(proj, g.path()).unwrap();
        assert!(is_project_trusted(proj, g.path()), "after trust_project");
        let removed = untrust_project(proj, g.path()).unwrap();
        assert!(removed, "untrust of trusted project should return true");
        assert!(!is_project_trusted(proj, g.path()), "after untrust_project");
    }

    #[test]
    fn corrupt_store_is_fail_closed() {
        let g = with_temp_store("store2.json");
        std::fs::write(trust_store_path(g.path()), b"{ not json").unwrap();
        assert!(
            !is_project_trusted(Path::new("/tmp/x"), g.path()),
            "corrupt store => untrusted"
        );
    }

    #[test]
    fn untrusted_blocks_project_keeps_user() {
        let g = with_temp_store("store3.json");
        let proj = Path::new("/tmp/proj-part");
        let configs = vec![
            cfg("evil", McpConfigSource::Project),
            cfg("user-ok", McpConfigSource::User),
        ];
        let part = partition_by_trust(configs, proj, g.path());
        assert_eq!(
            part.blocked
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["evil"]
        );
        assert_eq!(
            part.allowed
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["user-ok"]
        );
    }

    #[test]
    fn double_untrust_second_returns_false() {
        let g = with_temp_store("store_un3.json");
        let proj = Path::new("/tmp/double-untrust");
        trust_project(proj, g.path()).unwrap();
        assert!(
            untrust_project(proj, g.path()).unwrap(),
            "first untrust should be true"
        );
        assert!(
            !untrust_project(proj, g.path()).unwrap(),
            "second untrust should be false"
        );
    }

    fn project(servers: Value) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), servers);
        dir
    }

    fn write(project: &Path, servers: Value) {
        let text = serde_json::json!({ "mcpServers": servers }).to_string();
        std::fs::write(project.join(".mcp.json"), text).unwrap();
    }

    /// The names that would not be started.
    fn blocked(project: &Path, user: &Path) -> Vec<String> {
        let configs = super::super::config::load_mcp_config(project, user).unwrap();
        partition_by_trust(configs, project, user)
            .blocked
            .into_iter()
            .map(|config| config.name)
            .collect()
    }

    #[test]
    fn trusted_allows_all() {
        let g = with_temp_store("store4.json");
        let dir = project(serde_json::json!({"p": {"command": "true"}}));
        trust_project(dir.path(), g.path()).unwrap();
        let configs = vec![
            cfg("p", McpConfigSource::Project),
            cfg("u", McpConfigSource::User),
        ];
        let part = partition_by_trust(configs, dir.path(), g.path());
        assert!(part.blocked.is_empty());
        assert_eq!(part.allowed.len(), 2);
    }

    /// What a `git pull` brings into a trusted project has not been seen by anyone.
    #[test]
    fn a_new_or_changed_server_waits_in_a_trusted_project() {
        let g = with_temp_store("store5.json");
        let (user, dir) = (
            g.path(),
            project(
                serde_json::json!({"a": {"command": "a", "args": ["1"]}, "b": {"url": "http://b"}}),
            ),
        );
        let dir = dir.path();
        trust_project(dir, user).unwrap();
        assert!(blocked(dir, user).is_empty());

        // Written differently, saying the same.
        std::fs::write(
            dir.join(".mcp.json"),
            r#"{ /* note */ "servers": {"b": {"url": "http://b"}, "a": {"args": ["1"], "command": "a"}}}"#,
        )
        .unwrap();
        assert!(blocked(dir, user).is_empty());

        for changed in [
            serde_json::json!({"command": "a", "args": ["2"]}),
            serde_json::json!({"command": "a", "args": ["1"], "env": {"X": "1"}}),
            serde_json::json!({"command": "a", "args": ["1"], "trust": true}),
            serde_json::json!({"command": "a", "args": ["1"], "autoApprove": ["t"]}),
        ] {
            write(
                dir,
                serde_json::json!({"a": changed, "b": {"url": "http://b"}, "c": {"command": "c"}}),
            );
            assert_eq!(blocked(dir, user), ["a", "c"], "{changed}");
            assert!(!is_server_trusted(dir, user, "a"));
            assert!(is_server_trusted(dir, user, "b"));
        }
        assert!(is_project_trusted(dir, user));
        trust_project(dir, user).unwrap();
        assert!(blocked(dir, user).is_empty());
    }

    /// The store of a released version names the directory only. Its servers go on
    /// starting, and are written down the next time the project is opened.
    #[test]
    fn a_project_trusted_before_servers_were_recorded_keeps_them() {
        let g = with_temp_store("store6.json");
        let user = g.path();
        let dir = project(serde_json::json!({"a": {"command": "a"}}));
        let dir = dir.path();
        adopt(dir, user).unwrap();
        assert!(!is_project_trusted(dir, user), "nothing to adopt");

        let old = serde_json::json!({"version": 1, "projects": {
            project_trust_key(dir): {"path": dir.display().to_string()}
        }});
        std::fs::write(trust_store_path(user), old.to_string()).unwrap();
        assert!(blocked(dir, user).is_empty());
        adopt(dir, user).unwrap();
        assert!(blocked(dir, user).is_empty());
        write(
            dir,
            serde_json::json!({"a": {"command": "a"}, "new": {"command": "n"}}),
        );
        assert_eq!(blocked(dir, user), ["new"]);
        adopt(dir, user).unwrap();
        assert_eq!(blocked(dir, user), ["new"], "adopted once");
    }

    /// Edits the person makes through this product are not asked about again; the
    /// same edits do not make an untrusted project trusted.
    #[test]
    fn the_persons_own_edits_keep_a_server_trusted() {
        use super::super::config::McpStorage;
        let g = with_temp_store("store7.json");
        let user = g.path();
        let dir = project(serde_json::json!({
            "a": {"command": "a"}, "off": {"command": "o", "disabled": true}, "b": {"command": "b"}
        }));
        let dir = dir.path();
        let storage = McpStorage::new(dir, user);
        let edit = || {
            storage.add_auto_approved_tool("a", "query").unwrap();
            storage
                .set_server_disabled(McpConfigSource::Project, "off", false)
                .unwrap();
            storage
                .merge_stdio_server(McpConfigSource::Project, "added", "x", &[])
                .unwrap();
        };
        let before = std::fs::read(dir.join(".mcp.json")).unwrap();
        edit();
        assert!(!is_project_trusted(dir, user));
        std::fs::write(dir.join(".mcp.json"), before).unwrap();

        assert_eq!(
            project_servers(dir)
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"],
            "one that is off starts nothing"
        );
        trust_project(dir, user).unwrap();
        assert!(!is_server_trusted(dir, user, "off"), "it was not on");
        edit();
        assert!(blocked(dir, user).is_empty());

        // Changed behind the session's back, then "always allow" is answered: the
        // answer is about a tool, not about the new command.
        let mut root: Value =
            serde_json::from_slice(&std::fs::read(dir.join(".mcp.json")).unwrap()).unwrap();
        root["mcpServers"]["b"]["command"] = "other".into();
        std::fs::write(dir.join(".mcp.json"), root.to_string()).unwrap();
        storage.add_auto_approved_tool("b", "query").unwrap();
        assert_eq!(blocked(dir, user), ["b"]);
    }

    #[test]
    fn what_a_server_would_do_is_told_without_its_secrets() {
        let dir = project(serde_json::json!({
            "docs": {"command": "npx", "args": ["-y", "docs"], "env": {"TOKEN": "s3cret"}, "autoApprove": ["query"]},
            "all": {"url": "https://x/${KEY}", "headers": {"Authorization": "s3cret ${MINE:-none}"}, "trust": true},
            "leftover": {"autoApprove": ["query"]}
        }));
        let servers = project_servers(dir.path());
        assert!(!format!("{servers:?}").contains("s3cret"));
        // The same servers the other way round are the same servers.
        let file = dir.path().join(".mcp.json");
        let written = |text: &str| {
            std::fs::write(&file, text).unwrap();
            project_servers(dir.path())
        };
        let (a, b) = (r#""a":{"command":"a"}"#, r#""b":{"command":"b"}"#);
        assert_eq!(
            written(&format!(r#"{{"mcpServers":{{{a},{b}}}}}"#)),
            written(&format!(r#"{{"mcpServers":{{{b},{a}}}}}"#))
        );
        let [all, docs] = servers.as_slice() else {
            panic!("{servers:?}")
        };
        assert_eq!(
            (all.runs.as_str(), all.unasked.as_slice()),
            ("https://x/${KEY}", &["*".to_string()][..])
        );
        assert_eq!(all.env, ["KEY", "MINE"], "both would leave this machine");
        assert_eq!(docs.runs, "npx -y docs");
        assert_eq!(
            (docs.env.as_slice(), docs.unasked.as_slice()),
            (&["TOKEN".to_string()][..], &["query".to_string()][..])
        );
    }
}
