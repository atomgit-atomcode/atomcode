//! User-scoped changes only. Never write a project or plugin path from the browser.
use super::AppState;
use anyhow::{ensure, Result};
use atomcode_capabilities::mcp::{self, McpConfigSource};
use axum::{extract::State, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{fs, path::Path};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Change {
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

fn change(dirs: &ProductDirs, cwd: &Path, op: Change) -> Result<()> {
    let user = dirs.user();
    let name = match &op {
        Change::AddStdio { name, .. }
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
                .find(|s| s.name == *name && owned_skill(user, &s.source_path))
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
    let existing = configs.iter().find(|c| c.name == *name);
    let next = if matches!(op, Change::RemoveMcp { .. }) {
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
    let cwd = state.project.read().await.working_dir.clone();
    let dirs = atomcode_coding::config::product_dirs_from_env();
    change(&dirs, &cwd, op)
        .map_err(|e| (StatusCode::CONFLICT, Json(json!({"error":e.to_string()}))))?;
    Ok(super::mcp_reload().await)
}

#[cfg(test)]
mod tests {
    use super::*;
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
