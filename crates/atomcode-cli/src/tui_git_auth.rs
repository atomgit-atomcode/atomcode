//! Human-only SSH credential management. Secret input never enters commands or facts.
use async_trait::async_trait;
use atomcode_harness::seams::UiSvc;
use atomcode_i18n::product::{t, Msg};
use atomcode_plexus::{Context, Plugin};
use atomcode_tui::{
    command::{Category, Command, CommandSet, Outcome},
    keymap::Action,
    plugin::{CommandsSvc, RepaintSvc, SecretInputSvc},
    sheet::{List, Piece, Row, Sheet, Tone},
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub const ROW: &str = "tui-git-auth";
pub fn row_layer() -> String {
    format!("[[insert]]\nname = \"{ROW}\"\n")
}
pub struct GitAuthRow {
    pub user_dir: PathBuf,
}
#[derive(Default)]
struct State {
    next: u64,
    operation: Option<Operation>,
}
struct Operation {
    id: u64,
    stop: Arc<AtomicBool>,
    waiting: Arc<AtomicBool>,
    abort: tokio::task::AbortHandle,
}
type Shared = Arc<Mutex<State>>;
fn cancel(state: &Shared, disposing: bool) -> bool {
    let state = state.lock().expect("git-auth state poisoned");
    if let Some(operation) = &state.operation {
        operation.stop.store(true, Ordering::Release);
        if disposing || operation.waiting.load(Ordering::Acquire) {
            operation.abort.abort();
        }
        true
    } else {
        false
    }
}
/// How long leaving may wait for an operation to end. Stopping a key-loading
/// worker takes some 10 ms; a system keyring call cannot be stopped at all.
const LEAVE_WITHIN: Duration = Duration::from_millis(500);
/// Cancel, and see it through: the process exits right after the screen, and an
/// operation cut off there leaves the worker it started running.
fn finish(state: &Shared, within: Duration) {
    if !cancel(state, true) {
        return;
    }
    let deadline = Instant::now() + within;
    while state
        .lock()
        .expect("git-auth state poisoned")
        .operation
        .is_some()
    {
        if Instant::now() >= deadline {
            tracing::warn!("a git-auth operation was still running when the screen closed");
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
struct Flight {
    state: Shared,
    id: u64,
}
impl Drop for Flight {
    fn drop(&mut self) {
        let mut state = self.state.lock().expect("git-auth state poisoned");
        if state.operation.as_ref().is_some_and(|op| op.id == self.id) {
            state.operation = None;
        }
    }
}
#[async_trait]
impl Plugin for GitAuthRow {
    fn name(&self) -> &'static str {
        ROW
    }
    fn inject(&self) -> &'static [&'static str] {
        &["tui-commands", "tui-secret-input"]
    }
    fn description(&self) -> &'static str {
        "human-only SSH authentication setup through masked input"
    }
    async fn apply(&self, ctx: &Context, _: &Value) -> Result<(), String> {
        let state = Arc::new(Mutex::new(State::default()));
        load_registered(&self.user_dir, std::env::current_exe(), &state, ctx);
        let ending = state.clone();
        let _ = ctx.effect(move || {
            finish(&ending, LEAVE_WITHIN);
        });
        ctx.require::<CommandsSvc>()
            .map_err(|e| e.to_string())?
            .add(Arc::new(GitAuthCommands {
                root: self.user_dir.clone(),
                state,
            }))?;
        Ok(())
    }
}
/// Load the registered keys into the agent behind the screen, as this row's
/// operation in progress: `/git-auth cancel` stops it, leaving stops it, and a
/// second operation waits its turn. Only a failure is said.
fn load_registered(
    root: &Path,
    executable: std::io::Result<PathBuf>,
    state: &Shared,
    ctx: &Context,
) {
    // One small file; with nothing registered there is nothing to start.
    if matches!(atomcode_auth::git_ssh::has_registrations(root), Ok(false)) {
        return;
    }
    let mut held = state.lock().expect("git-auth state poisoned");
    held.next += 1;
    let id = held.next;
    let stop = Arc::new(AtomicBool::new(false));
    let flight = Flight {
        state: state.clone(),
        id,
    };
    let (root, stopping, ctx) = (root.to_path_buf(), stop.clone(), ctx.clone());
    let task = tokio::spawn(async move {
        let cancelled = stopping.clone();
        let loaded = tokio::task::spawn_blocking(move || -> anyhow::Result<usize> {
            let _flight = flight;
            atomcode_auth::git_ssh::unlock_registered_cancellable(&root, &executable?, || {
                stopping.load(Ordering::Acquire)
            })
        })
        .await;
        // Whoever cancelled it has been told so already.
        if matches!(loaded, Ok(Ok(_))) || cancelled.load(Ordering::Acquire) {
            return;
        }
        tracing::warn!("registered SSH keys were not loaded at startup");
        if let Some(ui) = ctx.service::<UiSvc>() {
            ui.say(&t(Msg::GitAuthAutoLoadFailed));
        }
    });
    held.operation = Some(Operation {
        id,
        stop,
        waiting: Arc::new(AtomicBool::new(false)),
        abort: task.abort_handle(),
    });
}
struct GitAuthCommands {
    root: PathBuf,
    state: Shared,
}
fn command_path(action: &str, path: &Path) -> String {
    format!(
        "/git-auth {action} {}",
        serde_json::to_string(&path.to_string_lossy()).expect("string serializes")
    )
}
fn path_arg(args: &str) -> Result<PathBuf, Msg<'static>> {
    let path = if args.starts_with('"') {
        serde_json::from_str::<String>(args).map_err(|_| Msg::GitAuthPathInvalid)?
    } else {
        args.to_owned()
    };
    if path.is_empty() || path.len() > 8192 || path.contains(['\r', '\n', '\0']) {
        return Err(Msg::GitAuthPathMissing);
    }
    let path = if let Some(tail) = path.strip_prefix("~/") {
        dirs::home_dir().ok_or(Msg::GitAuthNoHome)?.join(tail)
    } else {
        PathBuf::from(path)
    };
    Ok(path)
}
fn open(title: &str, rows: Vec<Row>, summary: &str) -> Outcome {
    Outcome::Do(Action::OpenSheet(Sheet::list(
        List::new("git-auth", title, rows)
            .summary(vec![Piece::new(summary, Tone::Muted)])
            .empty(t(Msg::GitAuthNoKeys)),
    )))
}
async fn menu(root: &Path, busy: bool) -> anyhow::Result<Outcome> {
    use atomcode_auth::git_ssh::{registered_keys, RegistrationState};
    let root = root.to_path_buf();
    let keys = tokio::task::spawn_blocking(move || registered_keys(&root)).await??;
    let mut rows = vec![
        Row::new("/git-auth keys", t(Msg::GitAuthRowKeys)).about(t(Msg::GitAuthRowKeysAbout)),
        Row::new("/git-auth unlock", t(Msg::GitAuthRowUnlock)).about(t(Msg::GitAuthRowUnlockAbout)),
        Row::new("/git-auth status", t(Msg::GitAuthRowStatus)).about(t(Msg::GitAuthRowStatusAbout)),
    ];
    for key in keys {
        rows.push(
            Row::new(
                command_path("key", &key.path),
                key.path.display().to_string(),
            )
            .about(match key.state {
                RegistrationState::Active => match key.lifetime_secs {
                    Some(seconds) => t(Msg::GitAuthKeyLoadsFor {
                        minutes: seconds / 60,
                    }),
                    None => t(Msg::GitAuthKeyLoads),
                },
                RegistrationState::PendingCleanup => t(Msg::GitAuthKeyOff),
                RegistrationState::Missing => t(Msg::GitAuthKeyMissing),
                RegistrationState::Unavailable => t(Msg::GitAuthKeyUnavailable),
            }),
        );
    }
    if busy {
        rows.push(Row::new("/git-auth cancel", t(Msg::GitAuthRowCancel)));
    }
    Ok(open(
        &t(Msg::GitAuthMenuTitle),
        rows,
        &t(if busy {
            Msg::GitAuthMenuBusyNote
        } else {
            Msg::GitAuthMenuNote
        }),
    ))
}
fn candidates(directory: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(entries) = std::fs::read_dir(directory) {
        for entry in entries.take(256).flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "pub") {
                let private = path.with_extension("");
                if private.is_file() && private.to_str().is_some() {
                    paths.push(private);
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}
#[async_trait]
impl CommandSet for GitAuthCommands {
    fn id(&self) -> &'static str {
        ROW
    }
    fn commands(&self) -> Vec<Command> {
        vec![Command::said_taking(
            "git-auth",
            t(Msg::CmdCatalogGitAuthUsage),
            t(Msg::CmdCatalogGitAuth),
        )
        .with_category(Category::Config)
        .taking_a_secret()]
    }
    async fn run(&self, _: &str, args: &str, ctx: &Context) -> Outcome {
        let (verb, rest) = args
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((args.trim(), ""));
        let rest = rest.trim();
        if verb == "cancel" {
            return Outcome::Said(
                t(if cancel(&self.state, false) {
                    Msg::GitAuthCancelAsked
                } else {
                    Msg::GitAuthNothingRunning
                })
                .into_owned(),
            );
        }
        if verb.is_empty() || verb == "help" {
            let busy = self.state.lock().unwrap().operation.is_some();
            return menu(&self.root, busy).await.unwrap_or_else(|e| {
                Outcome::Refused(
                    t(Msg::GitAuthRegistryUnreadable {
                        error: &e.to_string(),
                    })
                    .into_owned(),
                )
            });
        }
        if verb == "keys" {
            let paths = dirs::home_dir()
                .map(|home| candidates(&home.join(".ssh")))
                .unwrap_or_default();
            return open(
                &t(Msg::GitAuthPickKeyTitle),
                paths
                    .iter()
                    .map(|path| Row::new(command_path("setup", path), path.display().to_string()))
                    .collect(),
                &t(Msg::GitAuthPickKeyNote),
            );
        }
        let path = if matches!(
            verb,
            "setup"
                | "remember"
                | "remember-hour"
                | "remember-day"
                | "key"
                | "forget"
                | "confirm-forget"
        ) {
            match path_arg(rest) {
                Ok(path) => Some(path),
                Err(e) => return Outcome::Refused(t(e).into_owned()),
            }
        } else if rest.is_empty() && matches!(verb, "unlock" | "status") {
            None
        } else {
            return Outcome::Refused(t(Msg::GitAuthUsePanel).into_owned());
        };
        if verb == "setup" {
            let path = path.unwrap();
            return open(
                &t(Msg::GitAuthLifetimeTitle),
                vec![
                    Row::new(
                        command_path("remember", &path),
                        t(Msg::GitAuthLifetimeAgent),
                    ),
                    Row::new(
                        command_path("remember-hour", &path),
                        t(Msg::SpanHours { n: 1 }),
                    ),
                    Row::new(
                        command_path("remember-day", &path),
                        t(Msg::SpanHours { n: 24 }),
                    ),
                ],
                &t(Msg::GitAuthLifetimeNote),
            );
        }
        let lifetime = match verb {
            "remember-hour" => Some(3600),
            "remember-day" => Some(86400),
            _ => None,
        };
        let verb = if matches!(verb, "remember-hour" | "remember-day") {
            "remember"
        } else {
            verb
        };
        if verb == "key" {
            let path = path.unwrap();
            return open(
                &t(Msg::GitAuthKeyTitle),
                vec![Row::new(
                    command_path("forget", &path),
                    t(Msg::GitAuthKeyForget),
                )],
                &path.display().to_string(),
            );
        }
        if verb == "forget" {
            let path = path.unwrap();
            return open(
                &t(Msg::GitAuthForgetTitle),
                vec![
                    Row::new(
                        command_path("confirm-forget", &path),
                        t(Msg::GitAuthForgetYes),
                    ),
                    Row::new("/git-auth", t(Msg::GitAuthBack)),
                ],
                &t(Msg::GitAuthForgetNote),
            );
        }
        let ui = match ctx.require::<UiSvc>() {
            Ok(ui) => ui,
            Err(_) => return Outcome::Refused(t(Msg::GitAuthNoScreen).into_owned()),
        };
        let secrets = match ctx.require::<SecretInputSvc>() {
            Ok(port) => port,
            Err(_) => return Outcome::Refused(t(Msg::GitAuthNoHiddenInput).into_owned()),
        };
        let repaint = ctx.service::<RepaintSvc>();
        let mut state = self.state.lock().unwrap();
        if state.operation.is_some() {
            return Outcome::Refused(t(Msg::GitAuthBusy).into_owned());
        }
        state.next += 1;
        let id = state.next;
        let stop = Arc::new(AtomicBool::new(false));
        let waiting = Arc::new(AtomicBool::new(verb == "remember"));
        let stopping = stop.clone();
        let awaiting_secret = waiting.clone();
        let flight = Flight {
            state: self.state.clone(),
            id,
        };
        let root = self.root.clone();
        let verb = verb.to_owned();
        let task = tokio::spawn(async move {
            let result: anyhow::Result<String> = async {
                if verb == "status" {
                    let _flight = flight;
                    return crate::git_auth_cmd::status_text(&root).await;
                }
                let secret = if verb == "remember" {
                    let prompt = t(Msg::GitAuthAskPassphrase {
                        key: &path.as_ref().unwrap().display().to_string(),
                    });
                    let answer = secrets.read(&prompt).await;
                    awaiting_secret.store(false, Ordering::Release);
                    let Some(answer) = answer else {
                        anyhow::bail!(t(Msg::GitAuthNotEntered));
                    };
                    Some(answer)
                } else {
                    None
                };
                tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
                    let _flight = flight;
                    if stopping.load(Ordering::Acquire) {
                        anyhow::bail!(t(Msg::GitAuthCancelled));
                    }
                    match verb.as_str() {
                        "remember" => {
                            atomcode_auth::git_ssh::remember_cancellable(
                                &root,
                                &path.unwrap(),
                                lifetime,
                                secret.unwrap(),
                                || stopping.load(Ordering::Acquire),
                            )
                            .map_err(crate::git_auth_cmd::in_words)?;
                            Ok(t(Msg::GitAuthRemembered).into_owned())
                        }
                        "unlock" => {
                            let count = atomcode_auth::git_ssh::unlock_registered_cancellable(
                                &root,
                                &std::env::current_exe()?,
                                || stopping.load(Ordering::Acquire),
                            )?;
                            Ok(format!(
                                "{} {}",
                                t(Msg::GitAuthLoaded { count }),
                                t(Msg::GitAuthLocalOnly)
                            ))
                        }
                        "confirm-forget" => {
                            atomcode_auth::git_ssh::forget(&root, &path.unwrap())?;
                            Ok(t(Msg::GitAuthForgotten).into_owned())
                        }
                        _ => unreachable!(),
                    }
                })
                .await
                .map_err(|_| anyhow::anyhow!(t(Msg::GitAuthTaskLost)))?
            }
            .await;
            match result {
                Ok(text) => ui.say(&text),
                Err(error) => ui.say(&t(Msg::GitAuthFailed {
                    error: &error.to_string(),
                })),
            }
            if let Some(repaint) = repaint {
                repaint.now();
            }
        });
        state.operation = Some(Operation {
            id,
            stop,
            waiting,
            abort: task.abort_handle(),
        });
        drop(state);
        Outcome::Quiet
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_round_trip_without_shell_interpretation_and_arguments_are_private() {
        for text in [
            "/tmp/my key",
            r"C:\Users\name\.ssh\id_ed25519",
            "/tmp/$(touch nope)",
        ] {
            let path = Path::new(text);
            let command = command_path("remember", path);
            assert_eq!(
                path_arg(command.strip_prefix("/git-auth remember ").unwrap()).unwrap(),
                path
            );
        }
        assert!(path_arg("bad\npath").is_err());
        let commands = GitAuthCommands {
            root: PathBuf::new(),
            state: Arc::default(),
        };
        assert!(commands.commands()[0].secret_args);
    }

    #[test]
    fn picker_only_lists_private_files_with_a_public_companion() {
        let temp = tempfile::tempdir().unwrap();
        for name in [
            "id_ed25519",
            "id_ed25519.pub",
            "orphan.pub",
            "config",
            "another",
        ] {
            std::fs::write(temp.path().join(name), "not read by picker").unwrap();
        }
        assert_eq!(
            candidates(temp.path()),
            vec![temp.path().join("id_ed25519")]
        );
    }

    fn screenless() -> atomcode_plexus::App {
        atomcode_plexus::App::new(
            atomcode_plexus::PluginRegistry::new(),
            atomcode_plexus::ConfigTree::from_layers(Vec::new()).unwrap(),
        )
    }

    #[tokio::test]
    async fn nothing_registered_starts_no_operation() {
        let temp = tempfile::tempdir().unwrap();
        let state: Shared = Arc::default();
        let ctx = screenless().context();
        load_registered(temp.path(), std::env::current_exe(), &state, &ctx);
        assert!(state.lock().unwrap().operation.is_none());
    }

    /// Start loading one registered key with a worker that never ends, and
    /// return once that worker runs: its state and its process id.
    #[cfg(unix)]
    async fn stuck_loading(root: &Path, ctx: &Context) -> (Shared, i32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir(root.join("auth")).unwrap();
        std::fs::write(
            root.join("auth/ssh-keys.json"),
            r#"{"version":1,"keys":[{"path":"/k","digest":"d","namespace":"n","lifetime_secs":null,"active":true}]}"#,
        )
        .unwrap();
        let worker = root.join("worker");
        // `$2` is the root it is handed. Written aside first: the file is there
        // only once the id is in it.
        std::fs::write(
            &worker,
            "#!/bin/sh\necho $$ > \"$2/pid.new\"\nmv \"$2/pid.new\" \"$2/pid\"\nexec sleep 60\n",
        )
        .unwrap();
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700)).unwrap();
        let state: Shared = Arc::default();
        load_registered(root, Ok(worker), &state, ctx);
        let pid = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(root.join("pid")) {
                    return pid.trim().parse().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the worker starts");
        (state, pid)
    }

    #[cfg(unix)]
    fn running(pid: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process is there.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// Startup loading never holds the screen, and what it started can be
    /// stopped from it while it runs.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_running_load_is_stopped_with_its_worker() {
        let temp = tempfile::tempdir().unwrap();
        let (state, pid) = stuck_loading(temp.path(), &screenless().context()).await;
        assert!(running(pid) && state.lock().unwrap().operation.is_some());
        assert!(cancel(&state, false));
        tokio::time::timeout(Duration::from_secs(10), async {
            while state.lock().unwrap().operation.is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the operation clears itself");
        assert!(!running(pid));
    }

    /// The process exits right after the screen closes, so by then the worker
    /// has to be gone already, not merely told to go.
    #[cfg(unix)]
    #[tokio::test]
    async fn leaving_returns_with_the_worker_gone() {
        let temp = tempfile::tempdir().unwrap();
        let (state, pid) = stuck_loading(temp.path(), &screenless().context()).await;
        assert!(running(pid));
        finish(&state, Duration::from_secs(10));
        assert!(!running(pid));
    }

    #[tokio::test]
    async fn leaving_does_not_wait_for_what_cannot_be_stopped() {
        let state: Shared = Arc::default();
        let task = tokio::spawn(std::future::pending::<()>());
        state.lock().unwrap().operation = Some(Operation {
            id: 1,
            stop: Arc::default(),
            waiting: Arc::default(),
            abort: task.abort_handle(),
        });
        let started = Instant::now();
        finish(&state, Duration::from_millis(50));
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(50), "{waited:?}");
        // Far above the limit, for a loaded machine; far below never.
        assert!(waited < Duration::from_secs(5), "{waited:?}");
    }

    #[tokio::test]
    async fn an_old_operation_cannot_clear_its_replacement() {
        let state: Shared = Arc::default();
        let task = tokio::spawn(std::future::pending::<()>());
        let stop = Arc::new(AtomicBool::new(false));
        state.lock().unwrap().operation = Some(Operation {
            id: 2,
            stop: stop.clone(),
            waiting: Arc::new(AtomicBool::new(true)),
            abort: task.abort_handle(),
        });
        drop(Flight {
            state: state.clone(),
            id: 1,
        });
        assert!(state.lock().unwrap().operation.is_some());
        assert!(cancel(&state, false));
        assert!(stop.load(Ordering::Acquire));
        assert!(task.await.unwrap_err().is_cancelled());
        drop(Flight {
            state: state.clone(),
            id: 2,
        });
        assert!(state.lock().unwrap().operation.is_none());
    }
}
