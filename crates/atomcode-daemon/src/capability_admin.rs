//! User-scoped changes only. Never write a project or plugin path from the browser.
use super::AppState;
use anyhow::{ensure, Context, Result};
use atomcode_capabilities::mcp::{self, McpConfigSource};
use axum::{extract::State, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{fs, path::Path};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Change {
    ImportMcp {
        config: Value,
    },
    EditMcp {
        name: String,
        entry: Value,
    },
    ToggleMcp {
        name: String,
        disabled: bool,
        session: Option<String>,
    },
    ReconnectMcp {
        name: String,
        session: String,
    },
    AddStdio {
        name: String,
        command: String,
        args: Vec<String>,
    },
    AddHttp {
        name: String,
        url: String,
    },
    RemoveMcp {
        name: String,
    },
    AddSkill {
        name: String,
        description: String,
        body: String,
    },
    RemoveSkill {
        name: String,
    },
}

fn valid(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        && !name.starts_with('.')
        && !name.ends_with('.')
}

use atomcode_capabilities::{skills::SkillRegistry, ProductDirs};

pub(crate) fn skill_registry(dirs: &ProductDirs, cwd: &Path) -> SkillRegistry {
    let mut registry = SkillRegistry::new();
    atomcode_capabilities::plugin::loader::reload_skill_registry(&mut registry, dirs, cwd);
    registry
}

pub(crate) fn owned_skill(user: &Path, path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    let skills = user.join("skills");
    dir.parent() == Some(skills.as_path())
        && path.ends_with("SKILL.md")
        && !skills.is_symlink()
        && !dir.is_symlink()
        && !path.is_symlink()
}

pub(crate) async fn installed(State(state): State<AppState>) -> Json<Value> {
    let cwd = state.project.read().await.working_dir.clone();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let registry = skill_registry(&dirs, &cwd);
    let plugins: std::collections::BTreeSet<_> =
        atomcode_capabilities::plugin::loader::iter_installed_plugin_assets_for(&dirs, &cwd)
            .into_iter()
            .map(|p| p.plugin.to_ascii_lowercase())
            .collect();
    let commands: Vec<_> = registry
        .slash_commands()
        .into_iter()
        .filter(|c| {
            c.user_invocable
                && c.name
                    .split_once(':')
                    .is_some_and(|(ns, _)| plugins.contains(ns))
        })
        .map(|c| json!({"name":c.name,"description":c.description}))
        .collect();
    Json(json!({"writable":state.enforce_token,"plugins":plugins,"commands":commands}))
}

// Never echo command arguments, headers, environment values or URLs from disk.
// Only connection fields can be submitted. A pasted definition cannot grant trust.
fn connection(name: &str, entry: &Value) -> Result<Value> {
    let invalid = || {
        anyhow::anyhow!("Invalid MCP connection / 请检查命令、参数、环境变量或 HTTP 地址和请求头")
    };
    let fields = entry.as_object().ok_or_else(invalid)?;
    let stdio = fields.contains_key("command");
    let allowed = if stdio {
        &["command", "args", "env"][..]
    } else {
        &["url", "headers"][..]
    };
    ensure!(
        fields.keys().all(|k| allowed.contains(&k.as_str())
            || matches!(k.as_str(), "type" | "timeout_ms" | "disabled")),
        "Unsupported MCP field / 不支持此配置字段或授权设置"
    );
    if let Some(hint) = entry.get("type") {
        ensure!(
            if stdio {
                hint == "stdio"
            } else {
                hint == "http" || hint == "streamable-http"
            },
            "Transport mismatch / 连接方式不匹配"
        );
    }
    if stdio {
        let cmd = entry["command"].as_str().ok_or_else(invalid)?;
        ensure!(
            !cmd.trim().is_empty() && !cmd.contains('\0'),
            "Invalid command / 命令无效"
        );
    } else {
        let mut headers = Vec::new();
        if let Some(values) = entry.get("headers") {
            for (k, v) in values.as_object().ok_or_else(invalid)? {
                ensure!(!k.contains(':'), "Invalid header name / 请求头名称无效");
                headers.push(format!("{k}: {}", v.as_str().ok_or_else(invalid)?));
            }
        }
        mcp::merge_http_mcp_server_into_text(
            None,
            name,
            entry["url"].as_str().ok_or_else(invalid)?,
            &headers,
        )
        .map_err(|_| invalid())?;
    }
    let mut out = entry.clone();
    out["disabled"] = json!(true);
    mcp::parse_mcp_servers(
        &json!({"mcpServers":{(name):&out}}).to_string(),
        McpConfigSource::User,
    )
    .map_err(|_| invalid())?;
    Ok(out)
}

fn rewrite(
    before: Option<&str>,
    config: &Value,
    edit: Option<&str>,
    configs: &[mcp::McpServerConfig],
) -> Result<String> {
    let mut root: Value = serde_json::from_str(before.unwrap_or("{}"))
        .map_err(|_| anyhow::anyhow!("Cannot rewrite commented JSON / 请先处理配置文件中的注释"))?;
    let obj = root.as_object_mut().context("Invalid MCP configuration")?;
    let key = if obj.contains_key("servers") {
        "servers"
    } else {
        "mcpServers"
    };
    let servers = obj
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("Invalid MCP server list")?;
    let batch = if let Some(name) = edit {
        json!({(name):config})
    } else {
        let input = config
            .as_object()
            .context("Expected a JSON object / 请输入 JSON 对象")?;
        if input.contains_key("mcpServers") || input.contains_key("servers") {
            ensure!(
                input.len() == 1,
                "Unexpected top-level fields / 请只提供服务列表"
            );
            input.values().next().unwrap().clone()
        } else {
            config.clone()
        }
    };
    let batch = batch
        .as_object()
        .context("Expected a server map / 请输入服务名称和配置")?;
    ensure!(!batch.is_empty(), "No servers / 服务列表为空");
    for (name, definition) in batch {
        let existing = configs.iter().find(|c| c.name == *name);
        if edit.is_some() {
            ensure!(
                existing.is_some_and(|c| c.source == McpConfigSource::User)
                    && servers.contains_key(name),
                "Not a user server / 不是用户服务"
            );
        } else {
            ensure!(valid(name), "Invalid server name / 服务名称无效");
            ensure!(
                existing.is_none() && !servers.contains_key(name),
                "Server already exists / 存在重名服务，未导入"
            );
        }
        let mut next = connection(name, definition)?;
        if let Some(old) = servers.get(name) {
            // Keep restrictions, never transfer credentials or grants to a new executable.
            for k in [
                "allowedTools",
                "allowed_tools",
                "requiredExperimentalCapabilities",
                "required_experimental_capabilities",
            ] {
                if let Some(v) = old.get(k) {
                    next[k] = v.clone();
                }
            }
        }
        servers.insert(name.clone(), next);
    }
    Ok(format!("{}\n", serde_json::to_string_pretty(&root)?))
}

fn change(dirs: &ProductDirs, cwd: &Path, op: Change) -> Result<()> {
    let user = dirs.user();
    let name: &str = match &op {
        Change::ImportMcp { .. } => "",
        Change::ReconnectMcp { .. } => anyhow::bail!("Live session required"),
        Change::EditMcp { name, .. }
        | Change::ToggleMcp { name, .. }
        | Change::AddStdio { name, .. }
        | Change::AddHttp { name, .. }
        | Change::RemoveMcp { name }
        | Change::AddSkill { name, .. }
        | Change::RemoveSkill { name } => name,
    };

    let skills = user.join("skills");

    match &op {
        Change::AddSkill {
            description, body, ..
        } => {
            ensure!(
                (1..=64).contains(&name.chars().count())
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
                    && !name.starts_with('-')
                    && !name.ends_with('-')
                    && !name.contains("--"),
                "Invalid skill name / 技能名称限 1–64 个字母、汉字、数字、下划线或短横线"
            );
            ensure!(
                skill_registry(dirs, cwd).get(name).is_none(),
                "Skill already exists / 技能已存在"
            );
            let dir = skills.join(name);
            ensure!(
                !description.trim().is_empty()
                    && !description.contains(['\n', '\r'])
                    && !body.trim().is_empty(),
                "Invalid skill / 请填写单行描述和指令"
            );
            ensure!(
                !skills.is_symlink(),
                "Linked skills directory / 技能目录为符号链接"
            );
            fs::create_dir_all(&skills)?;
            fs::create_dir(&dir)?;
            let text = format!(
                "---\nname: {name}\ndescription: {}\n---\n{body}\n",
                serde_json::to_string(description)?
            );
            if let Err(e) = atomcode_capabilities::fs::atomic_write(
                &dir.join("SKILL.md"),
                text.as_bytes(),
                0o600,
            ) {
                let _ = fs::remove_dir(&dir);
                return Err(e.into());
            }
            return Ok(());
        }
        Change::RemoveSkill { .. } => {
            let registry = skill_registry(dirs, cwd);
            let skill = registry
                .user_invocable()
                .into_iter()
                .find(|s| s.name == name && owned_skill(user, &s.source_path))
                .ok_or_else(|| anyhow::anyhow!("Not a user skill / 不是用户技能"))?;
            let dir = skill.source_path.parent().unwrap();
            let backup = tempfile::Builder::new()
                .prefix("removed-skill-")
                .tempdir_in(user)?;
            fs::rename(dir, backup.path().join(dir.file_name().unwrap()))?;
            let _ = backup.keep();
            return Ok(());
        }
        _ => {}
    }
    let path = user.join("mcp.json");
    ensure!(
        !path.is_symlink(),
        "Linked MCP configuration / 配置为符号链接"
    );
    let before = match fs::read_to_string(&path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let configs = mcp::load_mcp_config_including_disabled(cwd, user)
        .map_err(|_| anyhow::anyhow!("Invalid MCP configuration / 请检查 MCP 配置"))?;
    let existing = configs.iter().find(|c| c.name == name);
    let next = if let Change::ImportMcp { config } = &op {
        rewrite(before.as_deref(), config, None, &configs)?
    } else if let Change::EditMcp { entry, .. } = &op {
        rewrite(before.as_deref(), entry, Some(name), &configs)?
    } else if let Change::ToggleMcp { disabled, .. } = &op {
        ensure!(
            existing.is_some_and(|c| c.source == McpConfigSource::User),
            "Not a user server / 不是用户服务"
        );
        mcp::set_mcp_server_disabled_in_text(before.as_deref().unwrap_or(""), name, *disabled)
            .map_err(|_| anyhow::anyhow!("Could not update MCP / 无法修改配置，请检查文件及注释"))?
    } else if matches!(op, Change::RemoveMcp { .. }) {
        ensure!(
            existing.is_some_and(|c| matches!(c.source, McpConfigSource::User)),
            "Not a user server / 不是用户服务"
        );
        let mut root: Value = serde_json::from_str(before.as_deref().unwrap_or(""))?;
        let mut removed = false;
        for key in ["mcpServers", "servers"] {
            if let Some(map) = root.get_mut(key).and_then(Value::as_object_mut) {
                removed |= map.remove(name).is_some();
            }
        }
        ensure!(removed, "Server missing / 服务不存在");
        format!("{}\n", serde_json::to_string_pretty(&root)?)
    } else {
        ensure!(
            valid(name),
            "Invalid name / 名称仅支持英文、数字、点、下划线和短横线"
        );
        ensure!(existing.is_none(), "Server already exists / 服务已存在");
        match &op {
            Change::AddHttp { url, .. } => {
                mcp::merge_http_mcp_server_into_text(before.as_deref(), name, url, &[])
            }
            Change::AddStdio { command, args, .. } => {
                mcp::merge_stdio_mcp_server_into_text(before.as_deref(), name, command.trim(), args)
            }
            _ => unreachable!(),
        }
        .map_err(|_| anyhow::anyhow!("Invalid MCP entry / 请检查命令或 HTTP 地址"))?
    };
    mcp::parse_mcp_servers(&next, McpConfigSource::User)
        .map_err(|_| anyhow::anyhow!("Invalid MCP configuration / MCP 配置无效"))?;
    ensure!(
        match before {
            Some(s) => fs::read_to_string(&path)? == s,
            None => !path.try_exists()?,
        },
        "Configuration changed / 配置已变化，请刷新"
    );
    atomcode_capabilities::fs::atomic_write(&path, next.as_bytes(), 0o600)?;
    Ok(())
}

pub(super) static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn apply(
    State(state): State<AppState>,
    Json(op): Json<Change>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !state.enforce_token {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error":"Authenticated daemon required / 请使用启用令牌认证的 daemon"})),
        ));
    }
    let _guard = LOCK.lock().await;
    use atomcode_coding::parts::McpAction;
    let live = match &op {
        Change::ReconnectMcp { name, session } => Some((session, name, McpAction::Reconnect)),
        Change::ToggleMcp {
            name,
            session: Some(session),
            disabled,
        } => Some((
            session,
            name,
            if *disabled {
                McpAction::Disable
            } else {
                McpAction::Enable
            },
        )),
        _ => None,
    };
    if let Some((session, name, action)) = live {
        crate::native_live::mcp_server_action(session, name.clone(), action)
            .await
            .map_err(|error| (StatusCode::CONFLICT, Json(json!({"error":refusal(&error)}))))?;
        return Ok(Json(json!({"runtime_reloaded":true})));
    }
    let cwd = state.project.read().await.working_dir.clone();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    // A changed or removed server is taken out of every session that connected it,
    // now: a reload waits for the turn, and until then the old program would go on
    // answering under a name the page shows as off. What is saved in its place is
    // off as well, so there is nothing to connect and no reload to do.
    let replaced = match &op {
        Change::EditMcp { name, .. } | Change::RemoveMcp { name } => Some(name.clone()),
        _ => None,
    };
    let connected = match &replaced {
        Some(name) => crate::native_live::sessions_with_user_mcp_server(name).await,
        None => Vec::new(),
    };
    change(&dirs, &cwd, op)
        .map_err(|e| (StatusCode::CONFLICT, Json(json!({"error":e.to_string()}))))?;
    let Some(name) = replaced else {
        return Ok(super::mcp_reload().await);
    };
    let mut everywhere = true;
    for session in connected {
        everywhere &= session.retire_mcp_server(name.clone()).await.is_ok();
    }
    Ok(Json(json!({"ok":everywhere,"runtime_reloaded":everywhere})))
}

/// Why a live action was not done, for the page to show. The runtime's own words
/// stay out of it: they can quote a command, a header or an address.
fn refusal(error: &crate::live_hub::HubError) -> &'static str {
    use crate::live_hub::HubError;
    match error {
        HubError::ActiveTurn => "A task is running. Try again when it has finished. / 任务正在进行，请等任务结束后再试。",
        HubError::McpPaused => "MCP is paused in this session. Resume it first. / 本会话已暂停 MCP，请先恢复。",
        HubError::Unbound | HubError::StaleBinding | HubError::RuntimeGenerationChanged { .. } => {
            "The session has changed. Refresh and check the active session. / 会话已变化，请刷新并检查当前会话。"
        }
        _ => "The server did not start or could not be changed. Its status in the list says why. / 服务没有启动或修改成功，原因见列表中该服务的状态。",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batch_import_is_atomic_and_cannot_grant_permissions() {
        let t = tempfile::tempdir().unwrap();
        let dirs = ProductDirs::new(t.path(), ".test-admin");
        let apply = |op| change(&dirs, t.path(), op);
        let import = |config| apply(Change::ImportMcp { config });
        let file = t.path().join("mcp.json");
        assert!(import(json!({"a":{"command":"echo"},"b":{"command":"x","trust":true}})).is_err());
        assert!(!file.exists());
        import(json!({"mcpServers":{"a":{"command":"echo","args":["one two"],"env":{"KEY":"secret"}},"b":{"url":"https://example.org/mcp","headers":{"X-Test":"demo"}}}})).unwrap();
        let before = fs::read_to_string(&file).unwrap();
        assert!(mcp::load_mcp_config(t.path(), t.path()).unwrap().is_empty());
        assert!(import(json!({"a":{"command":"overwrite"}})).is_err());
        assert!(import(json!({"bad":{"url":"file:///tmp"}})).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
        apply(Change::ToggleMcp {
            name: "a".into(),
            disabled: false,
            session: None,
        })
        .unwrap();
        assert_eq!(mcp::load_mcp_config(t.path(), t.path()).unwrap().len(), 1);
        apply(Change::EditMcp {
            name: "a".into(),
            entry: json!({"command":"new"}),
        })
        .unwrap();
        let updated = fs::read_to_string(&file).unwrap();
        assert!(!updated.contains("secret"));
        assert!(updated.contains("X-Test"));
        assert!(mcp::load_mcp_config(t.path(), t.path()).unwrap().is_empty());
    }

    #[test]
    fn edits_only_user_entries() {
        let t = tempfile::tempdir().unwrap();
        let user = t.path();
        let dirs = ProductDirs::new(user, ".test-admin");
        let apply = |op| change(&dirs, user, op);
        let add = || Change::AddHttp {
            name: "docs".into(),
            url: "https://example.org/mcp".into(),
        };
        fs::write(
            user.join("mcp.json"),
            r#"{"other":1,"servers":{"old":{"command":"echo"}}}"#,
        )
        .unwrap();
        apply(add()).unwrap();
        assert!(apply(add()).is_err());
        apply(Change::RemoveMcp {
            name: "docs".into(),
        })
        .unwrap();
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(user.join("mcp.json")).unwrap()).unwrap();
        assert_eq!(saved["other"], 1);
        assert_eq!(saved["mcpServers"]["old"]["command"], "echo");
        assert!(saved["mcpServers"].get("docs").is_none());
        fs::write(
            user.join(".mcp.json"),
            r#"{"mcpServers":{"old":{"command":"project"}}}"#,
        )
        .unwrap();
        assert!(apply(Change::RemoveMcp { name: "old".into() }).is_err());
    }
    #[test]
    fn skill_roundtrip() {
        let t = tempfile::tempdir().unwrap();
        let user = t.path();
        let dirs = ProductDirs::new(user, ".test-admin");
        let add = |name: &str| {
            change(
                &dirs,
                user,
                Change::AddSkill {
                    name: name.into(),
                    description: "Describe".into(),
                    body: "Run".into(),
                },
            )
        };
        assert!(add("../escape").is_err());
        add("demo").unwrap();
        assert!(add("demo").is_err());
        let reg = skill_registry(&dirs, user);
        let skill = reg.get("demo").unwrap();
        assert!(owned_skill(user, &skill.source_path));
        change(
            &dirs,
            user,
            Change::RemoveSkill {
                name: skill.name.clone(),
            },
        )
        .unwrap();
        assert!(!skill.source_path.exists());
        assert!(fs::read_dir(user)
            .unwrap()
            .flatten()
            .any(|entry| entry.path().join("demo/SKILL.md").is_file()));
    }
}
