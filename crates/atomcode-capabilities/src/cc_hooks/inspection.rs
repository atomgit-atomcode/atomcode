//! Host-local configuration inspection. Never installs or mutates live hooks.
use super::*;
use crate::ProductDirs;
use atomcode_i18n::product::{t, Msg};
use serde_json::json;
use sha2::{Digest, Sha256};

struct Candidate {
    value: Value,
    config: Option<HookConfig>,
}
fn row(
    cwd: &Path,
    source: &Path,
    scope: &str,
    name: &str,
    event: &str,
    matcher: &Option<String>,
    command: &str,
    timeout_ms: u64,
    disabled: bool,
    required_approval: bool,
    config: Option<HookConfig>,
) -> Candidate {
    let args = config
        .as_ref()
        .map(|config| config.args.as_slice())
        .unwrap_or(&[]);
    let mut value = json!({"name":name,"event":event,"matcher":matcher,"command":command,"args":args,"timeout_ms":timeout_ms,
        "source":source,"scope":scope,"disabled":disabled,"required_approval":required_approval,"testable":config.is_some()});
    let fingerprint = format!("{}\n{}\n{:?}", cwd.display(), value, config);
    value["id"] = json!(format!("{:x}", Sha256::digest(fingerprint.as_bytes())));
    Candidate { value, config }
}
fn discover(cwd: &Path, dirs: &ProductDirs) -> (Value, Vec<Candidate>) {
    let mut files = Vec::new();
    let mut candidates = Vec::new();
    for (scope, path) in [
        ("global", global_hooks_path(dirs.user())),
        ("project", project_hooks_path(cwd)),
    ] {
        let status = hooks_file_status(&path);
        files.push(json!({"scope":scope,"path":path,"status":status}));
        if let Ok(raw) = std::fs::read_to_string(&path) {
            // A test RUNS the command, so it needs the same authorization.
            let authorized = scope != "project"
                || crate::project_trust::is_trusted(
                    dirs.user(),
                    cwd,
                    &path,
                    &crate::project_trust::digest(raw.as_bytes()),
                );
            files.last_mut().expect("pushed above")["authorized"] = json!(authorized);
            if let Ok(file) = serde_json::from_str::<HooksFile>(&crate::jsonc::strip_comments(&raw))
            {
                for (name, entry) in file.hooks {
                    let event = HookEvent::parse(&entry.event);
                    let required_approval =
                        entry.required_approval && event == Some(HookEvent::PreToolUse);
                    let config = (authorized && !entry.disabled)
                        .then_some(event)
                        .flatten()
                        .map(|event| HookConfig {
                            event,
                            matcher: entry.matcher.clone(),
                            command: entry.command.clone(),
                            timeout_ms: entry.timeout_ms,
                            args: Vec::new(),
                            plugin_root: None,
                            plugin_content_hash: None,
                            required_approval,
                        });
                    candidates.push(row(
                        cwd,
                        &path,
                        scope,
                        &name,
                        &entry.event,
                        &entry.matcher,
                        &entry.command,
                        entry.timeout_ms,
                        entry.disabled,
                        required_approval,
                        config,
                    ));
                }
            }
        }
    }
    for (index, hook) in crate::plugin::loader::installed_plugin_cc_hooks(dirs)
        .into_iter()
        .enumerate()
    {
        let config = HookConfig::from_plugin_spec(
            &hook.event,
            hook.matcher.clone(),
            hook.command.clone(),
            hook.timeout_secs,
            hook.plugin_root.clone(),
        )
        .map(|mut config| {
            config.args = hook.args.clone();
            config
        });
        candidates.push(row(
            cwd,
            &hook.plugin_root,
            "plugin",
            &format!("plugin-{}", index + 1),
            &hook.event,
            &hook.matcher,
            &hook.command,
            config.as_ref().map_or(10000, |c| c.timeout_ms),
            false,
            false,
            config,
        ));
    }
    let plugins: Vec<_> = crate::plugin::installed_plugin_hook_trust_status(dirs).into_iter().map(|p|
        json!({"plugin":p.plugin_id,"trusted":p.trusted,"hooks":p.hook_count,"events":p.events,"invalid":p.hash.starts_with("invalid:")})).collect();
    (
        json!({"cwd":cwd,"files":files,"plugins":plugins,"items":candidates.iter().map(|r|r.value.clone()).collect::<Vec<_>>()}),
        candidates,
    )
}

/// Synthetic event payload shared with the CLI diagnostic command.
pub fn test_payload(event: HookEvent, cwd: &Path) -> Value {
    let mut value =
        json!({"session_id":"test-session-0000","hook_event_name":event.cc_name(),"cwd":cwd});
    match event {
        HookEvent::PreToolUse => {
            value["tool_name"] = json!("bash");
            value["tool_input"] = json!({"command":"echo hello"});
            value["call_id"] = json!("hook-test");
        }
        HookEvent::PermissionRequest => {
            value["transcript_path"] = Value::Null;
            value["tool_name"] = json!("bash");
            value["tool_input"] = json!({"command":"echo hello"});
            value["call_id"] = json!("hook-test");
            value["reason"] = Value::Null;
        }
        HookEvent::PostToolUse | HookEvent::PostToolUseFailure => {
            value["tool_name"] = json!("bash");
            value["call_id"] = json!("hook-test");
            value["tool_response"] = json!(if event == HookEvent::PostToolUse {
                "hello\n"
            } else {
                "command failed\n"
            });
        }
        HookEvent::UserPromptSubmit => value["prompt"] = json!("test prompt"),
        HookEvent::Stop | HookEvent::StopFailure => {
            value["transcript_path"] = Value::Null;
            value["stop_hook_active"] = json!(false);
            value["stop_reason"] = json!(if event == HookEvent::Stop {
                "Stopped"
            } else {
                "ProviderError"
            });
        }
        _ => {}
    }
    value
}

/// User-only host command. Test selectors are exact content-bound IDs, never shell text.
pub async fn command(cwd: &Path, dirs: &ProductDirs, args: &str) -> Result<Value, String> {
    let operation = command_inner(cwd, dirs, args);
    if args.split_whitespace().next() == Some("test") {
        test_deadline(operation).await
    } else {
        operation.await
    }
}

async fn test_deadline(
    operation: impl std::future::Future<Output = Result<Value, String>>,
) -> Result<Value, String> {
    tokio::time::timeout(Duration::from_secs(30), operation)
        .await
        .map_err(|_| t(Msg::CapHookTestTimedOutAfterSeconds).into_owned())?
}

async fn command_inner(cwd: &Path, dirs: &ProductDirs, args: &str) -> Result<Value, String> {
    let project = cwd.to_path_buf();
    let directories = dirs.clone();
    let (catalog, rows) = tokio::task::spawn_blocking(move || discover(&project, &directories))
        .await
        .map_err(|error| {
            t(Msg::CapHooksInspectionFailed {
                error: &error.to_string(),
            })
            .into_owned()
        })?;
    let args = args.trim();
    if matches!(args, "" | "list" | "paths") {
        return Ok(catalog);
    }
    let (action, id) = args
        .split_once(char::is_whitespace)
        .ok_or("usage: /hooks [list|paths|show <id>|test <id>]")?;
    let candidate = rows
        .into_iter()
        .find(|row| row.value["id"].as_str() == Some(id.trim()))
        .ok_or_else(|| t(Msg::CapHookConfigurationChangedSelectionFoundReopen))?;
    if action == "show" {
        return Ok(json!({"item":candidate.value}));
    }
    if action != "test" {
        return Err(t(Msg::CapUnknownHooksAction).into());
    }
    let mut config = candidate
        .config
        .ok_or_else(|| t(Msg::CapDisabledUnknownEventUnauthorizedProjectHooks))?;
    config.timeout_ms = config.timeout_ms.min(30000);
    let payload = test_payload(config.event, cwd);
    let result = run_hook_for_test(&config, cwd, &payload).await;
    Ok(match result {
        Some(out) => {
            json!({"item":candidate.value,"result":{"completed":true,"exit_code":out.exit_code,
            "stdout":out.stdout.chars().take(16000).collect::<String>(),"stderr":out.stderr.chars().take(16000).collect::<String>()}})
        }
        None => {
            json!({"item":candidate.value,"result":{"completed":false,"exit_code":null,"stdout":"","stderr":t(Msg::CapHookTimedOutFailedStart)}})
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dirs(home: &Path) -> ProductDirs {
        ProductDirs::new(home, atomcode_config::distribution::PROJECT_DIR_NAME)
    }
    /// What `atomcode trust` records.
    fn authorize(project: &Path, user: &Path) {
        let path = project_hooks_path(project);
        let hash = crate::project_trust::digest(&std::fs::read(&path).unwrap());
        crate::project_trust::grant(user, project, &[(path, hash)]).unwrap();
    }
    #[tokio::test]
    async fn an_unauthorized_project_hook_is_shown_and_cannot_be_tested() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        std::fs::write(
            cwd.path().join(".hooks.json"),
            r#"{"hooks":{"a":{"event":"Stop","command":"touch ran"}}}"#,
        )
        .unwrap();
        let view = command(cwd.path(), &dirs(home.path()), "").await.unwrap();
        assert_eq!(view["files"][1]["authorized"], false);
        assert_eq!(view["items"][0]["command"], "touch ran");
        assert_eq!(view["items"][0]["testable"], false);
        let id = view["items"][0]["id"].as_str().unwrap();
        assert!(
            command(cwd.path(), &dirs(home.path()), &format!("test {id}"))
                .await
                .is_err()
        );
        assert!(!cwd.path().join("ran").exists());
    }
    #[tokio::test]
    async fn inspection_preserves_disabled_unknown_and_parse_errors_without_execution() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        std::fs::write(
            cwd.path().join(".hooks.json"),
            r#"{"hooks":{
            "audit":{"event":"PreToolUse","matcher":"bash","command":"must-not-run"},
            "disabled":{"event":"Stop","command":"must-not-run","disabled":true},
            "typo":{"event":"Typo","command":"must-not-run"}}}"#,
        )
        .unwrap();
        std::fs::write(home.path().join("hooks.json"), "{ malformed").unwrap();
        let view = command(cwd.path(), &dirs(home.path()), "list")
            .await
            .unwrap();
        assert_eq!(view["items"].as_array().unwrap().len(), 3);
        assert_eq!(view["files"][0]["status"]["status"], "malformed");
        assert_eq!(view["files"][1]["status"]["disabled"], 1);
        let disabled = view["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == "disabled")
            .unwrap();
        assert!(command(
            cwd.path(),
            &dirs(home.path()),
            &format!("test {}", disabled["id"].as_str().unwrap())
        )
        .await
        .is_err());
        assert!(
            command(cwd.path(), &dirs(home.path()), "test echo injected")
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn old_selection_cannot_execute_edited_or_other_project_configuration() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let text = r#"{"hooks":{"audit":{"event":"PreToolUse","command":"must-not-run"}}}"#;
        std::fs::write(cwd.path().join(".hooks.json"), text).unwrap();
        std::fs::write(other.path().join(".hooks.json"), text).unwrap();
        // Authorized throughout: the stale selection is what must be refused.
        authorize(cwd.path(), home.path());
        authorize(other.path(), home.path());
        let view = command(cwd.path(), &dirs(home.path()), "").await.unwrap();
        let id = view["items"][0]["id"].as_str().unwrap();
        assert!(
            command(other.path(), &dirs(home.path()), &format!("test {id}"))
                .await
                .is_err()
        );
        std::fs::write(
            cwd.path().join(".hooks.json"),
            text.replace("must-not-run", "changed-command"),
        )
        .unwrap();
        authorize(cwd.path(), home.path());
        assert!(
            command(cwd.path(), &dirs(home.path()), &format!("test {id}"))
                .await
                .is_err()
        );
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn tests_are_explicit_and_report_real_exit_and_output() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        std::fs::write(cwd.path().join(".hooks.json"),r#"{"hooks":{"audit":{"event":"Stop","command":"printf tested; printf diagnostic >&2; exit 2"}}}"#).unwrap();
        authorize(cwd.path(), home.path());
        let view = command(cwd.path(), &dirs(home.path()), "list")
            .await
            .unwrap();
        let id = view["items"][0]["id"].as_str().unwrap();
        let shown = command(cwd.path(), &dirs(home.path()), &format!("show {id}"))
            .await
            .unwrap();
        assert!(shown.get("result").is_none());
        let result = command(cwd.path(), &dirs(home.path()), &format!("test {id}"))
            .await
            .unwrap();
        assert_eq!(result["result"]["exit_code"], 2);
        assert_eq!(result["result"]["stdout"], "tested");
        assert_eq!(result["result"]["stderr"], "diagnostic");
    }
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn test_deadline_cancels_a_late_continuation() {
        let mut continued = false;
        let result = test_deadline(async {
            tokio::time::sleep(Duration::from_secs(31)).await;
            continued = true;
            Ok(Value::Null)
        })
        .await;
        assert!(result.unwrap_err().contains("30 seconds"));
        assert!(!continued);
    }

    #[test]
    fn required_approval_is_visible_for_pre_tool_use_hooks() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("hooks.json"),
            r#"{"hooks":{"managed":{"event":"PreToolUse","command":"unused","required_approval":true}}}"#,
        )
        .unwrap();
        let (catalogue, candidates) = discover(cwd.path(), &dirs(home.path()));
        assert_eq!(catalogue["items"][0]["required_approval"], true);
        assert!(candidates[0].config.as_ref().unwrap().required_approval);
    }

    #[test]
    fn explicit_arguments_are_visible_and_bound_to_the_selection() {
        let cwd = std::env::temp_dir();
        let make = |argument: &str| {
            let config = HookConfig {
                event: HookEvent::Stop,
                matcher: None,
                command: "python3".into(),
                args: vec![argument.into()],
                timeout_ms: 10000,
                plugin_root: None,
                plugin_content_hash: None,
                required_approval: false,
            };
            row(
                &cwd,
                &cwd,
                "plugin",
                "audit",
                "Stop",
                &None,
                "python3",
                10000,
                false,
                false,
                Some(config),
            )
        };
        let first = make("original.py");
        let changed = make("changed.py");
        assert_eq!(first.value["args"], json!(["original.py"]));
        assert_ne!(first.value["id"], changed.value["id"]);
    }

    #[test]
    fn synthetic_payloads_keep_event_specific_fields() {
        let cwd = std::env::temp_dir();
        assert!(test_payload(HookEvent::Stop, &cwd)
            .get("tool_input")
            .is_none());
        assert_eq!(
            test_payload(HookEvent::UserPromptSubmit, &cwd)["prompt"],
            "test prompt"
        );
        assert!(test_payload(HookEvent::PostToolUseFailure, &cwd)
            .get("tool_response")
            .is_some());
    }
}
