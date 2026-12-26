//! SkillHub supplies discovery metadata only. The registered marketplace and
//! user installation records remain authoritative for all operations.
use super::AppState;
use anyhow::{ensure, Context, Result};
use atomcode_capabilities::{
    plugin::{self, installer, marketplace, InstallScope},
    ProductDirs,
};
use axum::{extract::State, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MARKET: &str = "atomcode-plugins-official";
type Reply = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn source() -> Result<&'static str> {
    atomcode_config::endpoints::plugin_marketplaces()
        .iter()
        .find(|url| url.ends_with("/atomcode-plugins-official.git"))
        .map(String::as_str)
        .context("SkillHub disabled / 当前发行版未配置官方市场")
}

fn registered(dirs: &ProductDirs) -> Result<Option<marketplace::MarketplaceInfo>> {
    let found = marketplace::list_marketplaces(dirs)?
        .into_iter()
        .find(|m| m.name == MARKET);
    if let Some(m) = &found {
        ensure!(
            m.source == source()?,
            "Marketplace source mismatch / 同名市场来源与官方配置不符"
        );
    }
    Ok(found)
}

fn installed(dirs: &ProductDirs) -> Result<Vec<String>> {
    Ok(installer::list_installed(dirs)?
        .into_iter()
        .filter(|p| p.marketplace == MARKET && matches!(p.scope, InstallScope::User))
        .map(|p| p.plugin)
        .collect())
}

fn catalog(dirs: &ProductDirs, writable: bool) -> Result<Value> {
    // Read the website's generated JSON as data, never execute its JS.
    let raw = include_str!("../../../site/skillhub/skills-data.js");
    let text = raw
        .split_once("window.SKILLS_DATA=")
        .context("Missing SkillHub data")?
        .1;
    let data: Value = serde_json::from_str(text.trim().trim_end_matches(';'))?;
    let mut entries = BTreeMap::new();
    for item in data["skills"]
        .as_array()
        .context("Invalid SkillHub catalog")?
    {
        let name = marketplace::sanitize_name(item["n"].as_str().context("Invalid name")?);
        entries.insert(
            name,
            json!({
                "category":item["c"], "author":item["a"], "description":item["d"],
                "zh":item["dz"], "version":item["v"], "verified":item["ok"]==1, "link":item["h"]
            }),
        );
    }
    let registered = registered(dirs)?;
    if let Some(m) = &registered {
        let root = plugin::marketplaces_root(dirs.user())
            .context("No plugin home")?
            .join(MARKET);
        if root.exists() {
            if let Some(manifest) = plugin::load_marketplace_manifest(&root)? {
                entries.retain(|name, _| m.plugins.contains(name));
                for entry in manifest.plugins {
                    let name = marketplace::sanitize_name(&entry.name);
                    if !m.plugins.contains(&name) {
                        continue;
                    }
                    let row = entries.entry(name).or_insert_with(|| json!({}));
                    if let Some(v) = entry.version {
                        row["version"] = json!(v);
                    }
                    if let Some(d) = entry.description {
                        row["description"] = json!(d);
                    }
                }
            }
        }
    }
    let installed = installed(dirs)?;
    for name in &installed {
        entries.entry(name.clone()).or_insert_with(|| json!({}));
    }
    let rows: Vec<_> = entries
        .into_iter()
        .map(|(name, mut row)| {
            row["installed"] = json!(installed.contains(&name));
            row["name"] = json!(name);
            row
        })
        .collect();
    Ok(json!({"items":rows,"categories":data["cats"],"writable":writable && source().is_ok()}))
}

fn failure(message: &str) -> (StatusCode, Json<Value>) {
    (StatusCode::CONFLICT, Json(json!({"error":message})))
}

pub(crate) async fn list(State(state): State<AppState>) -> Reply {
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let writable = state.enforce_token;
    tokio::task::spawn_blocking(move || catalog(&dirs, writable))
        .await
        .map_err(|_| failure("SkillHub unavailable / 技能市场不可用"))?
        .map(Json)
        .map_err(|_| {
            failure("Check official marketplace registration / 请检查官方市场来源和目录文件")
        })
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Sync,
    Install { name: String },
    Uninstall { name: String },
    Update { name: String },
}

fn run(dirs: &ProductDirs, action: Action) -> Result<()> {
    let url = source()?;
    let current = registered(dirs)?;
    let name = match &action {
        Action::Sync => {
            if current.is_some() {
                marketplace::update_marketplace(dirs, MARKET)?;
            } else {
                marketplace::add_marketplace(dirs, url)?;
            }
            return Ok(());
        }
        Action::Install { name } | Action::Uninstall { name } | Action::Update { name } => name,
    };
    ensure!(
        !name.is_empty() && marketplace::sanitize_name(name) == *name,
        "Invalid plugin name"
    );
    let present = installed(dirs)?.contains(name);
    if matches!(action, Action::Uninstall { .. }) {
        ensure!(present, "Not installed");
        return installer::uninstall(dirs, name, MARKET, InstallScope::User);
    }
    ensure!(
        present == matches!(action, Action::Update { .. }),
        "Installation changed"
    );
    let market = match current {
        Some(m) => m,
        None => marketplace::add_marketplace(dirs, url)?,
    };
    ensure!(
        market.name == MARKET && market.source == url && market.plugins.contains(name),
        "Plugin unavailable"
    );
    if present {
        installer::refresh_user_plugin(dirs, name, MARKET)?;
    } else {
        installer::ensure_plugin_installed(dirs, name, MARKET, url)?;
    }
    Ok(())
}

pub(crate) async fn apply(State(state): State<AppState>, Json(action): Json<Action>) -> Reply {
    if !state.enforce_token {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error":"Authentication required / 需要令牌认证"})),
        ));
    }
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let message = match action {
        Action::Update { .. } => "Update failed. Check the catalog and network connection. / 更新失败，请检查目录和网络连接。",
        Action::Sync => "Could not sync SkillHub. Check Git and network access. / 同步失败，请检查 Git 和网络连接。",
        Action::Uninstall { .. } => "Uninstall failed. Refresh the list. / 卸载失败，请刷新列表。",
        Action::Install { .. } => "Install failed. Sync the catalog and check Git access. / 安装失败，请同步目录并检查 Git 访问权限。",
    };
    // Keep the write serialized even if the browser disconnects during Git.
    tokio::spawn(async move {
        // Its own lock: Git may take minutes, and an MCP or skill change writes none
        // of the same files.
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = LOCK.lock().await;
        let result = tokio::task::spawn_blocking(move || run(&dirs, action)).await;
        match result {
            Ok(Ok(())) => Ok(super::mcp_reload().await),
            Ok(Err(error)) => {
                tracing::warn!("SkillHub change failed: {error:#}");
                Err(failure(message))
            }
            Err(_) => Err(failure(message)),
        }
    })
    .await
    .map_err(|_| failure(message))?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browse_offline_and_reject_paths() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(temp.path(), ".test");
        let c = catalog(&dirs, false).unwrap();
        assert!(c["items"].as_array().unwrap().len() > 100);
        assert_eq!(c["writable"], false);
        assert!(run(
            &dirs,
            Action::Install {
                name: "../bad".into()
            }
        )
        .is_err());
        assert!(run(
            &dirs,
            Action::Uninstall {
                name: "absent".into()
            }
        )
        .is_err());
    }

    #[test]
    fn installed_state_tracks_the_user_plugin_store() {
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(temp.path(), ".test");
        let root = plugin::plugins_root(dirs.user()).unwrap();
        let market = root.join("marketplaces").join(MARKET);
        fs::create_dir_all(market.join(".claude-plugin")).unwrap();
        fs::create_dir_all(market.join("plugins/demo")).unwrap();
        let Ok(url) = source() else { return };
        let state = json!({"version":1,"marketplaces":{(MARKET):{"source":url,"git_commit":"test","added_at":"test","plugins":["demo"]}}});
        fs::write(root.join("marketplaces.json"), state.to_string()).unwrap();
        fs::write(market.join(".claude-plugin/marketplace.json"),json!({"name":MARKET,"plugins":[{"name":"demo","source":"./plugins/demo","version":"1.2.3"}]}).to_string()).unwrap();
        let name = || "demo".to_string();
        run(&dirs, Action::Install { name: name() }).unwrap();
        let c = catalog(&dirs, true).unwrap();
        assert_eq!(c["items"][0]["installed"], true);
        assert_eq!(c["items"][0]["version"], "1.2.3");
        assert!(run(&dirs, Action::Install { name: name() }).is_err());
        run(&dirs, Action::Update { name: name() }).unwrap();
        run(&dirs, Action::Uninstall { name: name() }).unwrap();
        assert!(installed(&dirs).unwrap().is_empty());
        let mut fake = state;
        fake["marketplaces"][MARKET]["source"] = json!("https://example.org/other.git");
        fs::write(root.join("marketplaces.json"), fake.to_string()).unwrap();
        assert!(run(&dirs, Action::Install { name: name() }).is_err());
    }
}
