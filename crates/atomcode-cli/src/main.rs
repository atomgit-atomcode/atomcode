// Swap in mimalloc on Windows — the default HeapAlloc is the biggest single
// contributor to per-keystroke render latency (hundreds of small Line/Span
// clones per frame). No-op on macOS/Linux where the system allocator is fine.
#[cfg(target_os = "windows")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Result;
use atomcode_i18n::product::{t, Msg};
use clap::{ArgGroup, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;

mod cloud_cmd;
mod file_log;
use atomcode::browser_cmd;
use atomcode::git_auth_cmd;
mod grape_cmd;
mod headless_json;
mod lsp_cmd;
mod model_cmd;
mod review;
mod schedule_cmd;
mod sessions_cmd;
mod skill_cmd;
mod status_cmd;
mod telemetry_cmd;
mod trust_cmd;
mod trust_picker;
mod vision;
use atomcode::uninstall;

// Redirect ATOMCODE_HOME to a throwaway temp dir before any test in this binary
// runs, so unit tests never persist into the developer's real `~/.atomcode`.
// An inherited shell ATOMCODE_HOME is replaced; individual tests may install
// their own temporary home after this ctor runs.
#[cfg(test)]
#[ctor::ctor]
fn _isolate_atomcode_home() {
    atomcode_kernel::test_support::isolate_home();
}

/// Which language this binary's own tests assert in — the same reason the lib
/// says it once (`_tests_assert_in_chinese` in `lib.rs`).
#[cfg(test)]
#[ctor::ctor]
fn _tests_assert_in_chinese() {
    atomcode_config::i18n::set_locale(atomcode_config::locale::Locale::ZhCn);
}

use atomcode_capabilities::mcp::{
    load_mcp_config, login_mcp_oauth, merge_http_mcp_server_into_json_file,
    merge_http_oauth_mcp_server_into_json_file, merge_stdio_mcp_server_into_json_file,
    McpHttpAuthConfig, McpOAuthLoginOptions, McpOAuthStep, McpTokenStore, McpTransportConfig,
};
use atomcode_coding::UserInput;
use atomcode_config::config::Config;

use atomcode_auth as auth;
use atomcode_telemetry::{
    config::{resolve, ProcessEnv},
    event::SessionMode,
    notice, CliOverride, CurrentContext, Event, Telemetry,
};

/// Set during CLI parsing for headless requests so startup errors, the panic hook and the
/// top-level error handler can skip TUI cleanup. In headless mode raw mode
/// was never enabled, so calling `disable_raw_mode` would be a wasted ioctl
/// and on Windows can panic if the console handle isn't a real TTY.
static HEADLESS_MODE: AtomicBool = AtomicBool::new(false);

/// Restore terminal state if (and only if) we ever entered TUI mode.
/// No-op in headless mode — see [`HEADLESS_MODE`].
///
/// TUI mode (v4.23.2+) runs entirely in the primary screen via the
/// append-only RetainedRenderer — we never emit `\x1b[?1049h`, so there
/// is no `LeaveAlternateScreen` counterpart to issue here.
///
/// On the GRACEFUL path mouse mode, cursor visibility, autowrap, DECSTBM
/// and the Kitty keyboard protocol are restored by `RetainedRenderer` /
/// `TerminalGuard` Drops. But the release profile sets `panic = "abort"`,
/// so on a crash NO destructor unwinds and none of those Drops run —
/// this hook is the only cleanup that executes. Disabling raw mode alone
/// left the Kitty protocol armed, so the parent shell echoed every
/// post-crash keypress as a literal `[27u` / `[99;5u` CSI-u report. We
/// therefore emit the full panic-safe restore sequence (idempotent on
/// the graceful path) before dropping raw mode.
// 停下的理由怎么映成通知里的那一档,现在住在 `host.rs`:交互那一侧
// 发通知的是它,而 headless 和它必须对同一批理由说同一句话。
use atomcode::host::notify_stop_reason;

fn headless_completion_exit_code(
    completion: &atomcode_coding::TurnCompletion,
    current: i32,
) -> i32 {
    match completion {
        // Snapshot failure is a failure of the completion contract itself;
        // the kernel reason inside it cannot turn the variant into success.
        atomcode_coding::TurnCompletion::SnapshotUnavailable { .. } => current.max(1),
        atomcode_coding::TurnCompletion::Completed { reason, .. } => match reason {
            atomcode_kernel::event::StopReason::Cancelled => 130,
            atomcode_kernel::event::StopReason::Stopped => current,
            _ => current.max(1),
        },
    }
}

fn headless_denial_exit_code(current: i32, had_denial: bool) -> i32 {
    if current == 0 && had_denial {
        2
    } else {
        current
    }
}

fn headless_completion_notify_reason(
    completion: &atomcode_coding::TurnCompletion,
) -> atomcode_capabilities::notify::NotifyStopReason {
    match completion {
        atomcode_coding::TurnCompletion::Completed { reason, .. } => notify_stop_reason(*reason),
        atomcode_coding::TurnCompletion::SnapshotUnavailable { .. } => {
            atomcode_capabilities::notify::NotifyStopReason::Error
        }
    }
}

/// The theme the row-assembled screen is told: `--theme` for this launch, else
/// `[ui] theme` — which the settings panel and `/config ui.theme` write, and
/// which this screen used to ignore, so a person who picked light there got
/// no change and no way to make one stick. `auto` is `None`: ask the terminal.
/// (`ATOMCODE_THEME` still beats both; see `atomcode_tui::theme::forced`.)
fn screen_theme(
    flag: Option<&str>,
    configured: atomcode_config::config::UiTheme,
) -> Option<String> {
    use atomcode_config::config::UiTheme;
    flag.map(str::to_string).or(match configured {
        UiTheme::Auto => None,
        UiTheme::Dark => Some("dark".into()),
        UiTheme::Light => Some("light".into()),
    })
}

fn restore_terminal_if_tui() {
    if HEADLESS_MODE.load(Ordering::Relaxed) {
        return;
    }
    // Startup can reject a Windows pipe transport before either screen takes
    // over. Cleanup must not then change its unrelated hidden console's mode.
    #[cfg(windows)]
    if atomcode_tui::surface::validate_interactive_io().is_err() {
        return;
    }
    atomcode_tui::surface::emergency_restore();
    let _ = crossterm::terminal::disable_raw_mode();
}

/// Resolve the working directory at startup. **Always** uses the current
/// working directory unless the user explicitly passed `-C / --dir`.
///
/// We deliberately do **not** read `~/.atomcode/recent_dirs.txt` (or any other
/// "remembered" path). The previous implementation silently substituted the
/// first entry of recent_dirs for the user's cwd, which made commands like
/// `atomcode -p "describe this project"` operate on whatever directory the
/// TUI happened to visit last — a violation of least surprise. recent_dirs
/// remains a TUI picker convenience only; it must never override cwd.
fn resolve_working_dir(cli_dir: Option<PathBuf>) -> PathBuf {
    if let Some(d) = cli_dir {
        atomcode_capabilities::pathnorm::canonicalize(&d).unwrap_or(d)
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }
}

/// The on-exit "how to resume this session" hint, mirroring codex's
/// `To continue this session, run …`. Headless shows the `-p … --resume <id>`
/// form (what continues a pipe run); the TUI shows the `resume <id>` subcommand.
/// Pure so the wording/forms are unit-tested.
fn resume_hint_line(session_id: &str, headless: bool, zh: bool) -> String {
    // The wording lives in the table with everything else; `zh` stays a
    // parameter rather than a read of the global locale because this function
    // is pure and its two forms are unit-tested side by side.
    atomcode::resume_hint_line(BIN_NAME, session_id, headless, zh)
}

fn print_exit_resume_hints(lines: &[String]) -> io::Result<()> {
    use std::io::IsTerminal;
    let stdout = io::stdout();
    let output = atomcode::exit_resume_output(lines, stdout.is_terminal());
    let mut out = stdout.lock();
    out.write_all(output.as_bytes())?;
    out.flush()
}

/// What session to resume at launch, unified across `--continue`, `--resume`,
/// and the `resume` subcommand so one code path (see the launch flow) drives it.
enum ResumeSelector {
    /// The most recent session with messages (`--continue` / bare `resume`).
    Latest,
    /// An explicit id or name (`--resume <x>` / `resume <x>`).
    Specific(String),
}

/// Resolve a `--resume`/`resume <selector>` value to a concrete session id within
/// a project's scanned catalog: an exact `id` match wins; otherwise the
/// most-recently-updated session whose `name` equals the selector. `None` when
/// nothing matches. Pure over the catalog so it is unit-tested without the store.
/// The catalog entry a `resume <id|name>` selector points at: exact id first,
/// then the most-recently-updated name match (names can repeat across sessions).
/// Single source of truth for the precedence rule, shared by the in-project and
/// cross-project resolvers so they can never drift.
fn find_catalog_entry<'a>(
    catalog: &'a [atomcode_capabilities::session::CatalogEntry],
    selector: &str,
) -> Option<&'a atomcode_capabilities::session::CatalogEntry> {
    catalog.iter().find(|e| e.id == selector).or_else(|| {
        catalog
            .iter()
            .filter(|e| e.name == selector)
            .max_by_key(|e| e.updated_at_ms)
    })
}

fn resolve_in_catalog(
    catalog: &[atomcode_capabilities::session::CatalogEntry],
    selector: &str,
) -> Option<String> {
    find_catalog_entry(catalog, selector).map(|e| e.id.clone())
}

/// The sessions a `resume <id|name>` is matched against, across every project.
///
/// **An exact id is looked up in the raw catalog.** Fork lineages are collapsed
/// to their newest member for display and for NAME matching — a name must not
/// land on a stale fork sibling — but an id names one session, and the one a
/// fork's exit hint prints (`atomcode resume <fork id>`) is exactly the one the
/// collapse hides once the original has moved on. Collapsed first, that hint
/// answered "no session matches id or name … in any project" for a session
/// sitting on disk. (`collapse_fork_lineages` itself says exact-id loading is
/// meant to see past it.)
fn resume_candidates(
    mut entries: Vec<atomcode_capabilities::session::CatalogEntry>,
    selector: &str,
) -> Vec<atomcode_capabilities::session::CatalogEntry> {
    if let Some(at) = entries.iter().position(|e| e.id == selector) {
        return vec![entries.swap_remove(at)];
    }
    atomcode_capabilities::session::SessionManager::collapse_fork_lineages(&mut entries);
    entries
}

/// Outcome of resolving a `resume <id|name>` selector that was NOT found in the
/// current project, against the GLOBAL (all-projects) catalog. Plan A: a session
/// is anchored to its own directory (its recorded file paths only make sense
/// there), so resuming it means adopting that directory.
#[derive(Debug)]
enum ResumeElsewhere {
    /// Found in another project whose directory still exists → switch to it.
    SwitchTo { id: String, dir: std::path::PathBuf },
    /// Found in another project but its recorded directory is gone.
    DirMissing { dir: std::path::PathBuf },
    /// Not found in ANY project.
    NotFound,
}

/// Resolve `selector` against the global catalog: exact id first, then the
/// most-recently-updated name match (names can repeat across projects). The
/// chosen session's own `working_dir` is adopted iff it still exists.
/// `dir_exists` is injected so the decision is unit-testable without the FS.
fn resolve_resume_elsewhere(
    global: &[atomcode_capabilities::session::CatalogEntry],
    selector: &str,
    dir_exists: impl Fn(&std::path::Path) -> bool,
) -> ResumeElsewhere {
    match find_catalog_entry(global, selector) {
        Some(e) if dir_exists(&e.working_dir) => ResumeElsewhere::SwitchTo {
            id: e.id.clone(),
            dir: e.working_dir.clone(),
        },
        Some(e) => ResumeElsewhere::DirMissing {
            dir: e.working_dir.clone(),
        },
        None => ResumeElsewhere::NotFound,
    }
}

/// Truncate a string to at most `max_chars` *characters* (not bytes), replacing
/// any newlines with spaces and appending "..." when truncated.
///
/// Used for headless-mode log lines on stderr. **Counts characters, not bytes**,
/// so multi-byte UTF-8 (e.g. CJK) is safe — `&s[..N]` would panic when N falls
/// inside a multi-byte char.
fn truncate_log_line(s: &str, max_chars: usize) -> String {
    let single_line: String = s.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
    if single_line.chars().count() > max_chars {
        let head: String = single_line.chars().take(max_chars).collect();
        format!("{}...", head)
    } else {
        single_line
    }
}

/// Append a streaming reasoning/thinking `chunk` to `out`, maintaining a
/// single-line `[thinking] ...` representation across many tiny deltas.
///
/// `open` tracks whether a `[thinking]` line is currently open (i.e. has a
/// prefix written but no trailing newline). The first chunk gets a fresh
/// `[thinking] ` prefix; subsequent chunks append directly. Embedded newlines
/// inside a chunk are preserved, with each non-empty new line getting its own
/// `[thinking] ` prefix so multi-line thinking stays readable.
///
/// Pulled out of `run_headless` so it can be unit-tested without spinning up
/// the agent loop. Regression target: the old per-chunk `eprintln!` produced
/// "one word per line" output for streaming reasoning models.
fn format_thinking_chunk(out: &mut String, open: &mut bool, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    if !*open {
        out.push_str("[thinking] ");
        *open = true;
    }
    let mut parts = chunk.split('\n');
    if let Some(first) = parts.next() {
        out.push_str(first);
    }
    for part in parts {
        out.push('\n');
        *open = false;
        if !part.is_empty() {
            out.push_str("[thinking] ");
            out.push_str(part);
            *open = true;
        }
    }
}

fn format_verbose_tool_chunk(chunk: &str) -> std::borrow::Cow<'_, str> {
    match chunk.strip_prefix('\u{1e}') {
        Some(progress) => std::borrow::Cow::Owned(format!("[progress] {}\n", progress.trim_end())),
        None => std::borrow::Cow::Borrowed(chunk),
    }
}

/// Close any in-flight `[thinking]` line by writing a newline if one is open.
/// Mirrors the inline `close_thinking_line` used inside `run_headless`, but
/// writes to a buffer so it can be unit-tested.
fn close_thinking_chunk(out: &mut String, open: &mut bool) {
    if *open {
        out.push('\n');
        *open = false;
    }
}

/// True if `--dev` is present in argv. Used to skip every auto-update
/// path (pre-parse `apply_pending_upgrade` and the post-parse detached
/// stager). Scanned manually because one of those paths runs before clap
/// touches argv. The flag is also declared on
/// `Cli` so `clap::Parser` accepts it without erroring after the early
/// scan.
fn is_dev_mode() -> bool {
    std::env::args_os().skip(1).any(|a| a == "--dev")
}

/// True when the currently-running binary's filename ends in `.bak`.
/// `self_update::replace_binary` renames the previous version to
/// `atomcode.bak` (or `atomcode.exe.bak`) during an upgrade so the user
/// can roll back. Running that backup must NOT auto-upgrade — otherwise
/// rolling back is impossible: any launch of `.bak` would just overwrite
/// itself with the latest version again.
///
/// Defensive: if we can't read `current_exe()` for any reason, assume
/// we're the live binary (not backup) so auto-upgrade still works for
/// the common case.
fn is_running_as_backup() -> bool {
    std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|n| n.ends_with(".bak"))
        .unwrap_or(false)
}

/// Scan argv by hand to extract the value of --lang <VALUE> or --lang=VALUE.
/// This runs BEFORE clap parses the arguments, so that the i18n locale
/// can be set in time for clap to render localised --help text.
fn scan_argv_for_lang() -> Option<String> {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--lang" {
            return args.next().and_then(|value| value.into_string().ok());
        }
        if let Some(val) = arg.to_str().and_then(|value| value.strip_prefix("--lang=")) {
            return Some(val.to_string());
        }
    }
    None
}

/// Lightweight pre-parse of the default config path only, BEFORE clap renders
/// `--help` and BEFORE the authoritative `Config` load in `run()`. Resolves
/// the three fields that clap `--help` localisation needs: `language` (for
/// locale) and `brand_name` / `oauth_provider_name` (for `{brand}` / `{oauth}`
/// placeholder substitution in help text).
///
/// Single read + parse of the default config file — not three independent
/// scans. Env overrides (`ATOMCODE_BRAND_NAME` / `ATOMCODE_OAUTH_PROVIDER_NAME`)
/// are honoured so a `--help` launched under those env vars renders the
/// env-chosen brand, matching the post-load behaviour. Never an error path:
/// any read/parse failure falls back to defaults, matching the per-field
/// helpers it replaces.
struct PreScanConfig {
    language: Option<atomcode_config::i18n::Locale>,
    brand_name: String,
    oauth_provider_name: String,
}

fn scan_config_pre() -> PreScanConfig {
    let ui_default = atomcode_config::config::UiConfig::default();
    let mut result = PreScanConfig {
        language: None,
        brand_name: ui_default.brand_name,
        oauth_provider_name: ui_default.oauth_provider_name,
    };
    let path = atomcode_config::config::Config::default_path();
    if path.exists() {
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Ok(cfg) = toml::from_str::<atomcode_config::config::Config>(&content) {
                result.language = cfg.language;
                result.brand_name = cfg.ui.brand_name;
                result.oauth_provider_name = cfg.ui.oauth_provider_name;
            }
        }
    }
    // Env overrides take precedence, matching apply_env_overrides in the full load.
    if let Ok(v) = std::env::var("ATOMCODE_BRAND_NAME") {
        if !v.trim().is_empty() {
            result.brand_name = v;
        }
    }
    if let Ok(v) = std::env::var("ATOMCODE_OAUTH_PROVIDER_NAME") {
        if !v.trim().is_empty() {
            result.oauth_provider_name = v;
        }
    }
    result
}

/// Build the top-level clap Command with i18n-localised about and help text.
/// This replaces the default Cli::parse() flow so that --help output
/// respects the current locale (set by scan_argv_for_lang above).
fn build_i18n_command() -> clap::Command {
    use atomcode_config::i18n::{t, Msg};

    let cmd = Cli::command();

    // Mutate the top-level about
    let cmd = cmd.about(t(Msg::CliAbout).into_owned());

    // Mutate top-level argument help texts
    let cmd = cmd
        .mut_arg("continue_last", |a| {
            a.help(t(Msg::CliHelpContinue).into_owned())
        })
        .mut_arg("provider", |a| a.help(t(Msg::CliHelpProvider).into_owned()))
        .mut_arg("model", |a| a.help(t(Msg::CliHelpModel).into_owned()))
        .mut_arg("lang", |a| a.help(t(Msg::CliHelpLang).into_owned()))
        .mut_arg("config", |a| a.help(t(Msg::CliHelpConfig).into_owned()))
        .mut_arg("dir", |a| a.help(t(Msg::CliHelpDir).into_owned()))
        .mut_arg("prompt", |a| a.help(t(Msg::CliHelpPrompt).into_owned()))
        .mut_arg("prompt_file", |a| {
            a.help(t(Msg::CliHelpPromptFile).into_owned())
        })
        .mut_arg("images", |a| a.help(t(Msg::CliHelpImage).into_owned()))
        .mut_arg("verbose", |a| a.help(t(Msg::CliHelpVerbose).into_owned()))
        .mut_arg("dev", |a| a.help(t(Msg::CliHelpDev).into_owned()))
        .mut_arg("no_telemetry", |a| {
            a.help(t(Msg::CliHelpNoTelemetry).into_owned())
        })
        .mut_arg("dangerously_skip_permissions", |a| {
            a.help(t(Msg::CliHelpDangerouslySkipPermissions).into_owned())
        });

    // Mutate subcommand about texts
    let cmd = cmd
        .mut_subcommand("login", |s| s.about(t(Msg::CliAboutLogin).into_owned()))
        .mut_subcommand("logout", |s| s.about(t(Msg::CliAboutLogout).into_owned()))
        .mut_subcommand("status", |s| s.about(t(Msg::CliAboutStatus).into_owned()))
        .mut_subcommand("upgrade", |s| s.about(t(Msg::CliAboutUpgrade).into_owned()))
        .mut_subcommand("rollback", |s| {
            s.about(t(Msg::CliAboutRollback).into_owned())
        })
        .mut_subcommand("mcp", |s| s.about(t(Msg::CliAboutMcp).into_owned()))
        .mut_subcommand("daemon", |s| s.about(t(Msg::CliAboutDaemon).into_owned()))
        .mut_subcommand("webui", |s| s.about(t(Msg::CliAboutWebui).into_owned()))
        .mut_subcommand("telemetry", |s| {
            s.about(t(Msg::CliAboutTelemetry).into_owned())
        })
        .mut_subcommand("plugin", |s| s.about(t(Msg::CliAboutPlugin).into_owned()))
        .mut_subcommand("uninstall", |s| {
            s.about(t(Msg::CliAboutUninstall).into_owned())
        })
        .mut_subcommand("setup", |s| s.about(t(Msg::CliAboutSetup).into_owned()))
        .mut_subcommand("hooks", |s| s.about(t(Msg::CliAboutHooks).into_owned()));

    match atomcode_config::i18n::current_locale() {
        atomcode_config::locale::Locale::ZhCn => with_chinese_help(cmd, ""),
        atomcode_config::locale::Locale::En => cmd,
    }
}

/// The rest of the help in Chinese, for every command and flag below `path`.
/// The English is the doc comment on the clap definition itself.
fn with_chinese_help(mut cmd: clap::Command, path: &str) -> clap::Command {
    use clap::builder::{Resettable, StyledStr};
    // A summary for lists and `-h`, the whole text for `--help`.
    fn said(path: &str) -> Option<(StyledStr, Resettable<StyledStr>)> {
        let text = atomcode_i18n::cli_help::zh(path)?
            .replace("{dir}", atomcode_config::distribution::HOME_DIR_NAME);
        Some(match text.split_once("\n\n") {
            Some((summary, _)) => (summary.to_owned().into(), Some(text.into()).into()),
            None => (text.into(), None.into()),
        })
    }
    if let Some((summary, whole)) = said(path) {
        cmd = cmd.about(summary).long_about(whole);
    }
    if cmd.has_subcommands() {
        cmd = cmd.subcommand_value_name(atomcode_i18n::cli_chrome::COMMAND);
    }
    cmd = cmd.mut_args(|arg| match said(&help_path(path, &arg)) {
        Some((summary, whole)) => arg.help(summary).long_help(whole),
        None => arg,
    });
    cmd.mut_subcommands(|sub| {
        let path = format!("{path} {}", sub.get_name());
        with_chinese_help(sub, path.trim_start())
    })
}

/// What `atomcode_i18n::cli_help` calls `arg` of the command at `path`.
fn help_path(path: &str, arg: &clap::Arg) -> String {
    let name = match arg.get_long() {
        Some(long) => format!("--{long}"),
        None => format!("<{}>", arg.get_id()),
    };
    format!("{path} {name}").trim_start().to_owned()
}

/// Settle the language and the names a help text may mention, from the flag,
/// the environment and the default config file. For what is said before the
/// authoritative configuration is read.
fn settle_words_before_config() {
    let pre_scan = scan_config_pre();
    atomcode_config::i18n::set_locale(atomcode_config::i18n::resolve_initial_locale(
        scan_argv_for_lang().as_deref(),
        pre_scan.language,
    ));
    atomcode_config::i18n::set_brand(&pre_scan.brand_name, &pre_scan.oauth_provider_name);
    atomcode_coding::config::settle_dir_names(&atomcode_coding::config::product_dirs_from_env());
}

/// Print what the parser has to say (a help page, the version, a complaint
/// about the arguments) in the person's language, and exit as clap would.
///
/// `error` came from the parser with the English definitions. The arguments are
/// read again with the localised ones, because some of its pages (a command
/// that needs another one after it) quote them.
fn exit_with_parser_words(error: clap::Error) -> ! {
    use std::io::Write as _;
    settle_words_before_config();
    let error = match build_i18n_command().try_get_matches_from(std::env::args_os()) {
        Err(localised) => localised,
        Ok(_) => error,
    };
    if atomcode_config::i18n::current_locale() == atomcode_config::locale::Locale::En {
        error.exit();
    }
    let said = atomcode_i18n::cli_chrome::zh(&error.render().ansi().to_string());
    // A closed pipe is no reason to fail: clap ignores it as well.
    let _ = if error.use_stderr() {
        write!(anstream::stderr().lock(), "{said}")
    } else {
        write!(anstream::stdout().lock(), "{said}")
    };
    std::process::exit(error.exit_code());
}

/// Body of the detached upgrade-prep worker. One call to
/// `prepare_deferred_upgrade` (which fetches the manifest, downloads the
/// next version's binary if newer, verifies sha256, and writes
/// `pending.json`). On success the next parent-atomcode start will pick
/// up `pending.json` and apply. Silent: stdout/stderr are already /dev/null
/// (see `spawn_detached_upgrade_prep`), so any output would be discarded.
async fn run_prepare_upgrade_worker() -> i32 {
    let current = format!("v{}", env!("CARGO_PKG_VERSION"));
    // UpgradeEvent stream is per-byte progress; we don't surface it here
    // (parent is gone), so drain to /dev/null.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<atomcode_updater::UpgradeEvent>();
    tokio::spawn(async move { while rx.recv().await.is_some() {} });

    match atomcode_updater::prepare_deferred_upgrade(&current, tx).await {
        Ok(_) => 0,
        Err(_) => 1,
    }
}

/// Spawn a detached copy of this binary that runs the upgrade-prep worker
/// and exits. "Detached" means:
///   * New session on Unix (`setsid`) — parent's Ctrl+C goes to parent's
///     foreground process group only; the child is in its own and ignores it.
///   * `CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW` on Windows, same idea
///   * stdin/stdout/stderr → /dev/null so the child can't scribble over the
///     parent's terminal and has no reason to stay attached to it.
///
/// Does NOT wait for the child (we intentionally don't — that would recreate
/// the cancel-on-exit problem we're trying to solve). If spawning fails we
/// just drop the error; auto-upgrade is best-effort.
fn spawn_detached_upgrade_prep() {
    let exe = match atomcode_config::util::installed_exe() {
        Ok(p) => p,
        Err(_) => return,
    };

    let mut cmd = std::process::Command::new(&exe);
    cmd.env(INTERNAL_PREPARE_UPGRADE_ENV, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                // SAFETY(pre_exec): runs in the forked child before exec —
                // async-signal-safe libc ONLY. No allocation, locks, panics, or
                // non-reentrant calls, or the child can deadlock. libc::setsid() is safe.
                // Detach from parent's controlling terminal / process group.
                // Return value ignored — setsid only fails when caller is
                // already a process group leader (not our case post-fork).
                libc::setsid();
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    let _ = cmd.spawn();
}

const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("ATOMCODE_BUILD_ID"),
    env!("ATOMCODE_BUILD_DIRTY"),
    ")"
);

/// The name this binary is invoked as, taken from `[[bin]] name` rather than
/// repeated as a literal. It reaches the user in three places that must agree:
/// the `Usage:` line, the `--help` header, and the `complete -F` registration a
/// generated completion script installs. Renaming the bin used to leave all
/// three claiming the old name — and shell completion bound to a command that
/// no longer exists.
const BIN_NAME: &str = env!("CARGO_BIN_NAME");

#[derive(Parser)]
#[command(name = BIN_NAME, version = VERSION, about = "AI coding assistant in your terminal")]
#[command(group(
    ArgGroup::new("headless_input")
        .args(["prompt", "prompt_file"])
        .multiple(false)
))]
struct Cli {
    /// Run this preset once after the main task normally finishes, in the same session
    #[arg(long, value_name = "PROMPT")]
    follow_up: Option<String>,
    /// Launch a one-shot new-session follow-up using a UTF-8 JSON specification
    #[arg(long, value_name = "PATH", conflicts_with = "follow_up")]
    follow_up_new_file: Option<PathBuf>,
    /// Replace the coding persona only; retain tool and project instructions
    #[arg(long, conflicts_with = "system_prompt_file")]
    system_prompt: Option<String>,
    /// Read a replacement coding persona from a UTF-8 file
    #[arg(long, value_name = "PATH")]
    system_prompt_file: Option<std::path::PathBuf>,
    /// Append instructions after the selected coding persona
    #[arg(long, conflicts_with = "append_system_prompt_file")]
    append_system_prompt: Option<String>,
    /// Read appended persona instructions from a UTF-8 file
    #[arg(long, value_name = "PATH")]
    append_system_prompt_file: Option<std::path::PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,

    /// Continue the previous session instead of starting a new one
    #[arg(short = 'c', long = "continue")]
    continue_last: bool,

    /// Resume a SPECIFIC session by id or name (vs `--continue` = the last one).
    /// Headless: `-p "…" --resume <id>`. Interactive: `--resume <id>` (no `-p`)
    /// launches the TUI resumed on it — same as the `resume` subcommand.
    #[arg(long = "resume", value_name = "ID_OR_NAME", conflicts_with_all = ["continue_last", "ephemeral"])]
    resume: Option<String>,

    /// Provider to use (overrides config default)
    #[arg(long)]
    provider: Option<String>,

    /// Model to use; a configured provider/model selection switches the full route
    #[arg(long)]
    model: Option<String>,

    /// Set interface language (e.g. en, zh-CN, zh)
    #[arg(long)]
    lang: Option<String>,

    /// Path to config file
    #[arg(long, value_hint = clap::ValueHint::FilePath)]
    config: Option<PathBuf>,

    /// FIRST-RUN ONLY: seed the user's config from this file when they don't yet
    /// have one (`~/.atomcode/config.toml` absent). Copies it in once, then never
    /// touches it again — the user owns the writable copy. On read/parse failure,
    /// falls back to normal onboarding (never blocks startup). For offline/managed
    /// deploys (e.g. a bundled `atomcode-default-config.toml` shipped next to the
    /// binary): point this at that file via the launcher. Env: `ATOMCODE_SEED_CONFIG`.
    /// No-op when the user already has a config, so it's safe to always pass.
    /// Env `ATOMCODE_SEED_CONFIG` is honored as a fallback when the flag is absent.
    #[arg(long, value_name = "PATH", value_hint = clap::ValueHint::FilePath)]
    seed_config: Option<PathBuf>,

    /// Working directory (defaults to current directory)
    #[arg(long, short = 'C', value_hint = clap::ValueHint::DirPath)]
    dir: Option<PathBuf>,

    /// Prompt to run in headless (non-interactive) mode. If omitted, launches the TUI.
    #[arg(short = 'p', long)]
    prompt: Option<String>,

    /// Read the prompt from a file (alternative to -p). Useful for long prompts
    /// that would exceed ARG_MAX or whose trailing newlines matter.
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with = "prompt",
        value_hint = clap::ValueHint::FilePath
    )]
    prompt_file: Option<std::path::PathBuf>,

    /// Attach a local image to a headless prompt (repeatable).
    #[arg(
        long = "image",
        value_name = "PATH",
        value_hint = clap::ValueHint::FilePath,
        requires = "headless_input"
    )]
    images: Vec<PathBuf>,

    /// Run without creating, resuming, or writing session state (headless only).
    #[arg(long, requires = "headless_input", conflicts_with = "continue_last")]
    ephemeral: bool,

    /// Expose no tools, MCP servers, skills tools, or child-agent tools to the model
    /// (headless only).
    #[arg(long, requires = "headless_input")]
    no_tools: bool,

    /// Let the model read the project, but not change files, run commands or use the
    /// network (headless only).
    #[arg(
        long,
        requires = "headless_input",
        conflicts_with_all = ["no_tools", "dangerously_skip_permissions", "follow_up_new_file"]
    )]
    read_only: bool,

    /// Disable default pre-handoff review guidance; explicit /review remains available.
    #[arg(long)]
    no_review: bool,

    /// Headless stdout format: assistant text (default) or versioned JSON Lines.
    #[arg(
        long,
        value_enum,
        default_value_t = HeadlessOutputFormat::Text,
        requires = "headless_input"
    )]
    output_format: HeadlessOutputFormat,

    /// Require an enabled, catch-all required approval hook for headless tools.
    #[arg(
        long,
        requires = "headless_input",
        conflicts_with = "dangerously_skip_permissions"
    )]
    require_approval_hook: bool,

    /// Show tool calls, token usage, and turn summary on stderr (headless mode only).
    /// Without this flag, headless output is the assistant reply only — Claude Code -p style.
    #[arg(short = 'v', long)]
    verbose: bool,

    /// Disable auto-update for this launch. Skips applying any staged
    /// upgrade and skips the detached background stager. Use during
    /// local development so a
    /// fresh `cargo run` build isn't silently overwritten by the
    /// released binary.
    #[arg(long)]
    dev: bool,

    /// Disable telemetry for this invocation.
    #[arg(long = "no-telemetry", default_value_t = false, global = true)]
    pub no_telemetry: bool,

    /// Skip all permission prompts — auto-approve every tool call (bash,
    /// file edits, MCP, etc.). Equivalent to Claude Code's
    /// --dangerously-skip-permissions. The TUI shows a red ⚠ BYPASS
    /// badge while active. Use in CI/CD, eval harnesses, or when you
    /// trust the agent's built-in safety constraints.
    #[arg(
        short = 'y',
        long = "dangerously-skip-permissions",
        default_value_t = false
    )]
    pub dangerously_skip_permissions: bool,

    /// Open the full-screen UI assembled from plugin rows for this launch,
    /// whatever `[ui] screen` says. It is also what opens without a flag.
    #[arg(long, conflicts_with = "headless_input")]
    pub tui: bool,

    /// On the row-assembled screen: show the mascot.
    #[arg(long)]
    pub mascot: bool,

    /// On the row-assembled screen: `auto` (ask the terminal), `dark` or `light`.
    /// Without it, `[ui] theme` from the config file.
    #[arg(long, value_name = "THEME")]
    pub theme: Option<String>,

    /// On the row-assembled screen: show this holiday decoration now, whatever
    /// the date and `[ui] festive` say. For looking at it out of season; the
    /// welcome block needs a terminal at least 30 rows tall.
    #[arg(long, value_name = "HOLIDAY", value_parser = ["newyear", "spring"])]
    pub festive: Option<String>,

    /// Print what the terminal says its colours are and what every colour role
    /// of the row-assembled screen resolves to on it, then exit. For a screen
    /// that is hard to read: it says whether the terminal answered at all.
    #[arg(long)]
    pub probe_terminal: bool,

    /// On the row-assembled screen: leave the mouse to the terminal (its own
    /// selection works).
    #[arg(long = "no-mouse")]
    pub no_mouse: bool,

    /// With --tui: check that the screen's composition is sound, and exit. Needs
    /// no terminal and no provider.
    #[arg(long, requires = "tui")]
    pub audit: bool,

    /// With --tui: print one composed frame of the screen, and exit.
    #[arg(long, requires = "tui")]
    pub demo: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
enum HeadlessOutputFormat {
    #[default]
    Text,
    Jsonl,
}

#[derive(Subcommand)]
enum Commands {
    /// Look at the assets another AI coding agent left behind: instructions,
    /// skills, MCP servers, provider settings. Read-only unless --apply.
    Import {
        /// Print the report as JSON instead of text.
        #[arg(long)]
        json: bool,
        /// Import the provider accounts, asking before each one.
        #[arg(long)]
        apply: bool,
        /// Skip confirmation for user accounts without a literal credential.
        #[arg(long)]
        yes: bool,
    },

    /// Configure an externally installed isolated browser MCP.
    #[command(subcommand)]
    Browser(browser_cmd::BrowserCli),
    /// Enable, disable or diagnose the bundled Huawei Cloud sandbox integration.
    #[command(subcommand)]
    Cloud(cloud_cmd::CloudCli),
    /// Connect Grape once, then query and hand off tasks through native tools.
    #[command(subcommand)]
    Grape(grape_cmd::GrapeCli),
    /// Diagnose local Git authentication without retrieving credentials or contacting a remote.
    #[command(subcommand)]
    GitAuth(git_auth_cmd::GitAuthCli),
    /// Sign in with AtomGit OAuth and claim CodingPlan models in one
    /// flow: OAuth (if needed) → claim → fetch models → register
    /// providers → fetch status. Reports each step and exits.
    Login,
    /// Logout from AtomCode
    Logout,
    /// Show current login status
    Status {
        /// Print a versioned JSON document with login and CodingPlan status.
        #[arg(long)]
        json: bool,
    },
    /// Inspect configured models or change the default for future runs.
    #[command(subcommand)]
    Model(model_cmd::ModelCli),
    /// Show CodingPlan quota or recorded token usage for one session.
    Usage {
        /// Exact saved session ID from sessions list.
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// Print a single versioned JSON document.
        #[arg(long)]
        json: bool,
    },
    /// Inspect locally saved sessions.
    #[command(subcommand)]
    Sessions(sessions_cmd::SessionsCli),
    /// Resume a session in the TUI by ID or name.
    ///
    /// Omit the session to resume the most recent session in the current project.
    /// For headless mode, run `atomcode -p "<prompt>" --resume <id-or-name>`.
    Resume {
        /// Session ID or name to resume.
        session: Option<String>,
        /// Prompt to run in headless (non-interactive) mode instead of opening
        /// the TUI on the resumed session. Same as `-p` on `--resume`.
        #[arg(
            short = 'p',
            long,
            value_name = "PROMPT",
            conflicts_with = "prompt_file"
        )]
        prompt: Option<String>,
        /// Read the headless prompt from a UTF-8 file (alternative to `-p`).
        #[arg(long, value_name = "PATH", value_hint = clap::ValueHint::FilePath)]
        prompt_file: Option<std::path::PathBuf>,
    },
    /// Upgrade atomcode in-place to the latest released version
    Upgrade {
        /// Reinstall even when already on the latest version
        #[arg(long)]
        force: bool,
    },
    /// Roll back to the previous version (swap with .bak on disk)
    Rollback,
    /// Hidden alias for `atomcode login` — kept so existing scripts /
    /// muscle memory don't break after `/codingplan` and `atomcode
    /// codingplan` were folded into the unified `/login` flow.
    #[command(hide = true)]
    Codingplan,
    /// Review a diff and report structured findings, then exit.
    ///
    /// The one-shot form: no session, no screen. `/review` inside a session is
    /// the same agent reached the other way. Takes a git range, a PR, or a diff
    /// on stdin — `glab mr diff 5 | atomcode review --diff-file -`.
    Review(review::ReviewArgs),
    /// Manage MCP server entries in `.mcp.json` (similar to `claude mcp add`)
    #[command(subcommand)]
    Mcp(McpCli),
    /// Diagnose a configured local language server.
    #[command(subcommand)]
    Lsp(lsp_cmd::LspCli),
    /// Start the HTTP daemon for IDE integration (VS Code extension connects to this)
    Daemon {
        /// Port to listen on
        #[arg(long, default_value_t = atomcode_config::distribution::DAEMON_PORT)]
        port: u16,
        /// Client identifier for telemetry (e.g. "vscode", "atomcode-air")
        #[arg(long)]
        client: Option<String>,
        /// Idle-shutdown timeout in seconds; 0 disables. Env
        /// ATOMCODE_DAEMON_IDLE_TIMEOUT overrides. Default 1800 (30 min).
        #[arg(long)]
        idle_timeout: Option<u64>,
        /// Disable daemon API token authentication.
        #[arg(long)]
        no_auth: bool,
    },
    /// Start the web UI in a local browser (the server runs in this process)
    Webui {
        /// Port (default 13457, apart from the 13456 the VS Code extension uses)
        #[arg(long)]
        port: Option<u16>,
        /// Address to bind (default 127.0.0.1; 0.0.0.0 opens it to the network, protected
        /// by a token only, without TLS)
        #[arg(long)]
        host: Option<String>,
        /// Do not open a browser (for scripts and desktop clients); the URL is still printed
        #[arg(long)]
        no_open: bool,
        /// Reachable from this machine only; do not connect to the relay
        #[arg(long)]
        local: bool,
        /// Install as a resident service: starts at sign-in and outlives the terminal
        /// (127.0.0.1 only)
        #[arg(long, conflicts_with_all = ["uninstall_service", "service_status"])]
        install_service: bool,
        /// Remove the resident service
        #[arg(long, conflicts_with_all = ["service_status"])]
        uninstall_service: bool,
        /// Show the state of the resident service
        #[arg(long)]
        service_status: bool,
        /// Internal, for the Windows sign-in entry: start the service without a window and exit
        #[arg(long, hide = true)]
        resident_launch: bool,
    },
    /// Telemetry controls
    Telemetry {
        #[command(subcommand)]
        action: TelemetryAction,
    },
    /// Manage skill/command plugins (mirrors `claude plugin ...`).
    /// Operates on `$ATOMCODE_HOME/plugins/` shared with the TUI's `/plugin`
    /// slash command — anything installed via either path is visible to both.
    #[command(subcommand)]
    Plugin(PluginCli),
    /// Uninstall AtomCode: remove the binary, PATH edit, and (interactively)
    /// data under ~/.atomcode/. With no flags, runs interactively and asks
    /// per-group; pass --yes / --purge / --keep-data for non-interactive use.
    Uninstall {
        /// Skip prompts; use per-group default decisions
        /// (binary=yes, credentials=no, state=yes).
        #[arg(long)]
        yes: bool,
        /// Wipe ~/.atomcode/ entirely.
        #[arg(long, conflicts_with = "keep_data")]
        purge: bool,
        /// Keep ~/.atomcode/ entirely (only remove binary + PATH edit).
        #[arg(long)]
        keep_data: bool,
        /// Print the plan; do nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Check project capabilities and install optional tools after confirmation.
    Setup {
        /// Take over a stale lock AND force reinstall even if seeds are already present.
        #[arg(long)]
        force: bool,
        /// Inspect capabilities without installing seed skills.
        #[arg(long, conflicts_with = "install")]
        check: bool,
        /// Review a setup plan: ast-grep or context7. Requires --yes to apply it.
        #[arg(long, value_parser = ["ast-grep", "context7"])]
        install: Option<String>,
        /// Apply the requested installation/configuration plan.
        #[arg(long, requires = "install")]
        yes: bool,
    },
    /// Manage hooks (list, test, enable/disable)
    #[command(subcommand)]
    Hooks(HookCommands),
    /// Validate skill files and directories, then exit.
    #[command(subcommand)]
    Skill(skill_cmd::SkillCli),
    /// Review and authorize what this project brought (hooks, skill commands, allow rules, MCP servers)
    Trust {
        /// Authorize without asking. For automation that has reviewed the files.
        #[arg(long, conflicts_with = "revoke")]
        yes: bool,
        /// Remove this directory's authorization.
        #[arg(long)]
        revoke: bool,
    },
    /// Manage local scheduled tasks (add/list/remove/enable/disable).
    #[command(subcommand)]
    Schedule(schedule_cmd::ScheduleCli),
    /// Generate a shell completion script on stdout.
    Completion(CompletionCommand),
    /// Internal: askpass helper invoked by sudo/ssh via SUDO_ASKPASS / SSH_ASKPASS.
    /// Not intended for direct user invocation.
    #[command(name = "__askpass", hide = true)]
    Askpass {
        /// The prompt string forwarded by sudo/ssh (e.g. "[sudo] password:").
        prompt: String,
    },
    /// Run as an ACP agent over stdio, for editors such as Zed (experimental)
    ///
    /// Started by a client that speaks the Agent Client Protocol, not by hand:
    /// stdout carries only the JSON-RPC stream. The model comes from the same
    /// configuration as the terminal UI, and each session's directory from the
    /// client. Options such as --provider and --model go before `acp`.
    Acp,
    #[command(name = "__acp-login", hide = true)]
    AcpLogin,
}

#[derive(clap::Args)]
struct CompletionCommand {
    /// Shell to generate completions for.
    #[arg(value_enum, default_value_t = Shell::Bash)]
    shell: Shell,
}

/// Parse and serve `atomcode completion [SHELL]` before normal startup.
///
/// `Cli::try_parse` is intentionally used instead of hand-parsing argv so
/// global options and clap validation retain their canonical semantics. We
/// only surface a parse error early when argv contains the completion
/// subcommand token; every other invocation falls through to the existing
/// localized parse path.
fn try_print_shell_completion() -> bool {
    if !is_completion_invocation(std::env::args_os().skip(1)) {
        return false;
    }

    match Cli::try_parse() {
        Ok(Cli {
            command: Some(Commands::Completion(command)),
            ..
        }) => {
            print_shell_completion(command.shell, &mut std::io::stdout());
            true
        }
        Ok(_) => false,
        Err(error) => exit_with_parser_words(error),
    }
}

fn is_completion_invocation(args: impl IntoIterator<Item = std::ffi::OsString>) -> bool {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let Some(arg) = arg.to_str() else {
            return false;
        };
        match arg {
            // `--` ends root option parsing; anything after it is input, not
            // AtomCode's completion subcommand.
            "--" => return false,
            // Root flags that do not consume a value.
            "-c"
            | "--continue"
            | "-v"
            | "--verbose"
            | "--dev"
            | "--no-telemetry"
            | "-y"
            | "--dangerously-skip-permissions" => {}
            // Root options that consume the following argv item.
            "--provider" | "--model" | "--lang" | "--config" | "--seed-config" | "-C" | "--dir"
            | "-p" | "--prompt" | "--prompt-file" => {
                if args.next().is_none() {
                    return false;
                }
            }
            // Long options may carry their value after `=`.
            value
                if [
                    "--provider=",
                    "--model=",
                    "--lang=",
                    "--config=",
                    "--seed-config=",
                    "--dir=",
                    "--prompt=",
                    "--prompt-file=",
                ]
                .iter()
                .any(|prefix| value.starts_with(prefix)) => {}
            // The first root positional token is the subcommand.
            value if !value.starts_with('-') => return value == "completion",
            // Unknown/combined options belong to the canonical parser.
            _ => return false,
        }
    }
    false
}

fn completion_command() -> clap::Command {
    let source = Cli::command();
    let visible_subcommands = source
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
        .cloned()
        .collect::<Vec<_>>();

    clap::Command::new(BIN_NAME)
        .version(VERSION)
        .about("AI coding assistant in your terminal")
        .args(source.get_arguments().cloned())
        .groups(source.get_groups().cloned())
        .subcommands(visible_subcommands)
}

fn print_shell_completion(shell: Shell, out: &mut dyn Write) {
    let mut command = completion_command();
    clap_complete::generate(shell, &mut command, BIN_NAME, out);
}

/// Subcommands for hooks management
#[derive(Subcommand)]
enum HookCommands {
    /// List all loaded hooks with their status
    List,
    /// Test a loaded hook, matched by event name or a command substring
    Test {
        /// Which hook to test: an event name (e.g. `PreToolUse`) or a substring of
        /// the hook's `command`. NOT the `.hooks.json` key — keys are not retained
        /// when hooks are loaded, so `hooks list` (by event) and this matcher are
        /// how you name one.
        name: String,
    },
    /// Show hook configuration paths
    Paths,
}

#[derive(Subcommand)]
enum PluginCli {
    /// Download this build's pinned DSH runtime, preserving installed plugins and trust.
    InstallDshRuntime,
    /// Marketplace registry operations (add/remove/update/list).
    #[command(subcommand)]
    Marketplace(MarketplaceCli),
    /// Install a marketplace plugin or a DSH npm bundle (dsh:<npm-spec>).
    /// Spec format: `<plugin>@<marketplace>` (matches the slash command).
    Install {
        /// e.g. `ascend-model-agent-plugin@ascend-model-agent-plugin`
        spec: String,
        /// Explicitly allow one pending DSH package build key reported by pnpm.
        #[arg(long = "approve-build")]
        approved_builds: Vec<String>,
    },
    /// Uninstall a previously-installed plugin (does not touch its marketplace).
    Uninstall {
        /// e.g. `ascend-model-agent-plugin@ascend-model-agent-plugin`
        spec: String,
    },
    /// Allow this trusted DSH package version to make billable session-model calls.
    AllowDshModel { package: String },
    /// Revoke model access while keeping the package trusted for local execution.
    DenyDshModel { package: String },
    /// Allow the installed hook set or a selected DSH package version to run locally.
    Trust {
        /// Installed hook plugin, `plugin@marketplace`, or `dsh:<npm-name>` for a Node bundle.
        name: String,
        /// For a DSH package: the digest `atomcode plugin list` showed. Trust is
        /// refused if the installed contents have changed since.
        #[arg(long)]
        digest: Option<String>,
    },
    /// Revoke local execution trust for an installed hook set or DSH package.
    Untrust {
        /// Installed hook plugin, `plugin@marketplace`, or `dsh:<npm-name>` for a Node bundle.
        name: String,
    },
    /// List installed plugins.
    List,
}

#[derive(Subcommand)]
enum MarketplaceCli {
    /// Read a DSH format-1 plugin index, including exact versions and install sources.
    DshIndex {
        /// HTTPS index URL or local file URL.
        url: String,
    },
    /// Clone a marketplace git repo and register it locally.
    Add {
        /// Git URL (https or ssh) of a marketplace repo, owner/repo on GitHub, or host/owner/repo.
        url: String,
    },
    /// Drop a registered marketplace. Refuses if any plugin still installed.
    Remove {
        /// Marketplace name (the key shown by `marketplace list`).
        name: String,
    },
    /// Re-pull a registered marketplace and refresh its plugin index.
    Update { name: String },
    /// List registered marketplaces.
    List,
}

#[derive(Clone, Copy, ValueEnum)]
enum McpAddTransport {
    Stdio,
    Http,
}

#[derive(Clone, Copy, ValueEnum)]
enum McpAddScope {
    Project,
    User,
}

#[derive(Subcommand)]
enum McpCli {
    /// Add or replace a stdio or HTTP MCP server
    Add {
        /// Server key (tools appear as `mcp__<name>__…`)
        name: String,
        /// Executable and arguments (use -- before flags), or a single HTTP(S) URL
        #[arg(required = true, num_args = 1.., value_name = "COMMAND_OR_URL")]
        command: Vec<String>,
        #[arg(long, short = 't', value_enum, default_value = "stdio")]
        transport: McpAddTransport,
        /// Repeatable HTTP header. Stored verbatim. Prefer 'Authorization: Bearer ${TOKEN}'
        #[arg(long = "header", short = 'H', value_name = "NAME: VALUE")]
        headers: Vec<String>,
        /// Configuration location (default: project). User scope is equivalent to --global
        #[arg(long, short = 's', value_enum, conflicts_with = "global")]
        scope: Option<McpAddScope>,
        /// Write `~/.atomcode/mcp.json` instead of `<dir>/.mcp.json`
        #[arg(long)]
        global: bool,
        /// Directory for project `.mcp.json` (defaults to current directory)
        #[arg(short = 'C', long, value_hint = clap::ValueHint::DirPath)]
        dir: Option<PathBuf>,
    },
    /// Add GitHub's remote MCP server using OAuth.
    AddGithubOauth {
        /// Server key (tools appear as `mcp__<name>__…`)
        #[arg(default_value = "github")]
        name: String,
        /// Write `~/.atomcode/mcp.json` instead of `<dir>/.mcp.json`
        #[arg(long)]
        global: bool,
        /// Directory for project `.mcp.json` (defaults to current directory)
        #[arg(short = 'C', long, value_hint = clap::ValueHint::DirPath)]
        dir: Option<PathBuf>,
    },
    /// Complete OAuth login for a remote MCP server.
    Login {
        /// Server key in mcpServers (for GitHub, usually `github`)
        name: String,
        /// OAuth provider to use.
        #[arg(long, default_value = "github")]
        provider: String,
        /// OAuth client id. Defaults to ATOMCODE_GITHUB_MCP_CLIENT_ID.
        #[arg(long)]
        client_id: Option<String>,
        /// Environment variable containing the OAuth client secret.
        #[arg(long)]
        client_secret_env: Option<String>,
        /// OAuth scopes. Defaults to GitHub MCP's broad repo-oriented set.
        #[arg(long, value_delimiter = ',')]
        scopes: Vec<String>,
    },
    /// Remove saved OAuth credentials for a remote MCP server.
    Logout {
        /// Server key in mcpServers.
        name: String,
    },
}

#[derive(clap::Subcommand)]
pub enum TelemetryAction {
    /// Show current telemetry state and queue stats
    Status,
    /// Enable telemetry (writes to ~/.atomcode/config.toml)
    Enable,
    /// Disable telemetry (writes to ~/.atomcode/config.toml)
    Disable,
    /// Print pending queued events (never-sent)
    Dump {
        #[arg(long, default_value_t = 50)]
        last: usize,
        #[arg(long)]
        pretty: bool,
    },
    /// Clear queued events (does not change enabled state)
    Clear,
    /// Recover legacy .partial files after all older AtomCode processes stop
    Recover,
}

/// Environment variable set by this process for its re-exec'd child, so
/// the child knows which version it was just upgraded from and can show
/// a one-time "✓ Upgraded to vX.Y.Z" banner on the welcome screen.
/// The child clears this env var after reading it so grandchildren
/// (spawned tools, subprocesses) don't inherit a stale hint.
const UPGRADED_FROM_ENV: &str = atomcode::tui_opening::UPGRADED_FROM_ENV;

/// Env var the parent sets when spawning a detached upgrade-prep worker.
/// The child detects it at the very top of `main` and runs one
/// `prepare_deferred_upgrade` cycle in its own session (setsid'd) so the
/// parent can be Ctrl+C'd without cancelling the download.
const INTERNAL_PREPARE_UPGRADE_ENV: &str = "ATOMCODE_INTERNAL_PREPARE_UPGRADE";

fn main() {
    let process_start = std::time::Instant::now();
    // Remembered before an update in another window can rename this file.
    let _ = atomcode_config::util::installed_exe();
    // `read_file`'s PDF worker: this binary started again to parse one PDF in
    // a process of its own, so a file that crashes or hangs the parser costs
    // that process, not the session. It reads stdin, writes stdout and exits,
    // touching no config, log, terminal or runtime.
    if atomcode_capabilities::tools::pdf::run_worker_if_requested() {
        return;
    }
    // `NSPasteboard` is not safe on the Tokio/blocking workers where the TUI
    // asks for clipboard images. A re-exec'd helper stops here, on the actual
    // OS main thread, and writes only its clipboard result to stdout.
    if atomcode_tui::surface::run_clipboard_helper_if_requested() {
        return;
    }
    // Completion generation must be a pure, fast CLI operation: no helper
    // thread, Tokio runtime, log file, config read, telemetry, or updater.
    // Shells may invoke completion helpers frequently, so even best-effort
    // startup work here would turn Tab into network/filesystem activity.
    if try_print_shell_completion() {
        return;
    }

    // Before normal-launch I/O, logging or the Tokio runtime. Clipboard and
    // completion helpers above must not change the containing shell's encoding.
    atomcode_tui::surface::ensure_console_utf8();

    // Settle where the config tree is before anything reads it, so all eight
    // resolvers — and every child process that inherits our environment —
    // agree by construction. Deliberately AFTER the completion fast path: that
    // branch touches no config, and the comment above asks for it to stay bare.
    atomcode_config::distribution::bootstrap_home();

    // Offer ourselves as that worker. Without a path (an exotic platform
    // where the executable cannot be found) `read_file` reads PDFs as before:
    // binary, with the shell converters as the hint.
    if let Ok(exe) = std::env::current_exe() {
        atomcode_capabilities::tools::pdf::register_worker(exe);
    }

    // Run the entire program on a thread with a large, explicit stack.
    // Rust gives the *main* OS thread the platform-default stack — on
    // Windows that's only ~1 MB (vs 8 MB on Linux/macOS). The TUI event
    // loop, the synchronous codingplan/OAuth work, and the rustls TLS
    // handshakes all run on it via `block_on`, and a deep call chain there
    // can overflow 1 MB. A stack overflow on Windows kills the process via
    // an OS exception (STATUS_STACK_OVERFLOW) WITHOUT a Rust panic — so it
    // never reaches the crash-log hook and looks like a silent exit. A
    // 16 MB stack removes that platform asymmetry. (See the Windows
    // post-scan onboarding crash investigation.)
    let child = std::thread::Builder::new()
        .name("atomcode-main".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || real_main(process_start))
        .expect("failed to spawn atomcode main thread");
    // Under `panic = "abort"` a panic in the child already aborts the whole
    // process, so `join` only returns an error on an abnormal thread exit;
    // mirror Rust's conventional panic exit code in that case.
    if child.join().is_err() {
        std::process::exit(101);
    }
}

/// What this invocation is here to do, from the worker count's point of view.
///
/// The command line is **parsed** here rather than read as text: only the
/// parser knows which argument is a subcommand and which is an option's value
/// (`--resume daemon` names a session, it is not the server). Share the
/// successful parse with early dispatch and the normal run path.
///
/// The match in [`workload_of`] is exhaustive on purpose: a new subcommand does
/// not compile until someone says whether it runs an agent, so "a local command
/// quietly became an agent" cannot happen by omission — that direction would
/// hand an agent every core instead of its share.
fn workload(parsed: Option<&Cli>) -> atomcode::worker_threads::Workload {
    // The detached upgrade-prep child (see `spawn_detached_upgrade_prep`) is
    // handed no arguments — it runs this same binary with only the marker
    // variable set — so its command line is the bare launch, which by itself
    // says "the screen". It downloads one release and exits; no agent.
    if std::env::var(INTERNAL_PREPARE_UPGRADE_ENV).is_ok() {
        return atomcode::worker_threads::Workload::Local;
    }
    match parsed {
        Some(cli) => workload_of(cli.command.as_ref()),
        // `--help` and `--version` answer and exit. Any other parse failure is
        // reported by the run path a moment later, in the localised parser —
        // and it exits there without running an agent either.
        None => atomcode::worker_threads::Workload::Local,
    }
}

/// Which of the three kinds of invocation this is.
///
/// Errs towards `Agent`: that keeps the probe and the share, which is what the
/// program had before this distinction existed. The other direction — calling an
/// agent a local command — would give it every core and oversubscribe the
/// machine, which is the problem this module exists to fix.
fn workload_of(command: Option<&Commands>) -> atomcode::worker_threads::Workload {
    use atomcode::worker_threads::Workload;
    match command {
        // The servers answer clients for as long as those stay connected, and
        // may be doing work on everyone's behalf, so they keep the machine.
        Some(Commands::Daemon { .. } | Commands::Webui { .. } | Commands::Acp) => Workload::Server,
        // No subcommand is the screen (or a headless `-p` run). These drive an
        // agent from the command line: a resumed session, the login flow that
        // then opens the screen, and the one-shot review.
        None
        | Some(
            Commands::Resume { .. } | Commands::Login | Commands::Codingplan | Commands::Review(_),
        ) => Workload::Agent,
        // A scheduled task is an agent run — the store carries the prompt and
        // the lease; it is the same turn, reached from the scheduler.
        Some(Commands::Schedule(schedule_cmd::ScheduleCli::Run { .. })) => Workload::Agent,
        // What is left reads or writes local state and exits: it configures a
        // tool, prints a report, installs a plugin, swaps the binary. None of
        // them runs a turn, so none of them needs a share of the cores.
        Some(
            Commands::Import { .. }
            | Commands::Browser(_)
            | Commands::Cloud(_)
            | Commands::Grape(_)
            | Commands::GitAuth(_)
            | Commands::Logout
            | Commands::Status { .. }
            | Commands::Upgrade { .. }
            | Commands::Rollback
            | Commands::Mcp(_)
            | Commands::Lsp(_)
            | Commands::Telemetry { .. }
            | Commands::Plugin(_)
            | Commands::Uninstall { .. }
            | Commands::Setup { .. }
            | Commands::Hooks(_)
            | Commands::Trust { .. }
            | Commands::Completion(_)
            | Commands::Askpass { .. }
            | Commands::Skill(_)
            | Commands::Schedule(_)
            | Commands::Model(_)
            | Commands::Usage { .. }
            | Commands::Sessions(_)
            | Commands::AcpLogin,
        ) => Workload::Local,
    }
}

fn real_main(process_start: std::time::Instant) {
    // The worker count is shared out among the instances running on this
    // machine: one instance still gets every core (nothing changes for the
    // common case), several instances each take their share, so the total is
    // one worker per core instead of one per core *per instance* — as long as
    // they were all running when each of them started.
    // See `atomcode::worker_threads` for why, and for the override.
    //
    // The count has to be known here — the runtime is built around it. The
    // line saying so is written later, once the log subscriber exists: said
    // here it would go to a dispatcher that is still a no-op, and at `debug`
    // it would not have been written down either.
    let planning = std::time::Instant::now();
    let parsed = Cli::try_parse().ok();
    let plan = atomcode::worker_threads::plan(workload(parsed.as_ref()));
    let planned_in = planning.elapsed();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(plan.workers)
        // Worker threads (for `tokio::spawn`ed tasks) get a generous stack
        // too — same rationale as the main thread above.
        .thread_stack_size(8 * 1024 * 1024)
        .build()
        .expect("failed to build tokio runtime");
    rt.block_on(async_main(process_start, plan, planned_in, parsed));
}

/// 启动时该说的那几句「你现在的处境和默认不一样」。
///
/// 四件事,都是**人以为的默认不成立**的时候才说:审批被整个绕过、进程带着
/// 管理员权限跑、离线档开着(所以联网的工具、遥测、自更新都不动)、装着的
/// 插件带了钩子但还没被信任(所以那些钩子不跑)。每一条的共同点是:不说的话,
/// 人会以为是别的东西坏了。
///
/// 纯函数,拿的是已经问过环境的结果 —— 于是「有没有说」本身能被判据摆布。
/// 上一代默认屏正是在这里丢的:三条启动提示一条都没画,而没有任何一处会红。
fn launch_warnings(
    bypassing_approval: bool,
    is_admin: bool,
    offline: bool,
    untrusted_plugins: &[String],
) -> Vec<String> {
    use atomcode_i18n::product::{t, Msg};
    let mut out = Vec::new();
    if bypassing_approval {
        out.push(t(Msg::BypassWarningBanner).into_owned());
    }
    if is_admin {
        out.push(t(Msg::AdminWarningBanner).into_owned());
    }
    if offline {
        out.push(t(Msg::OfflineModeActive).into_owned());
    }
    if !untrusted_plugins.is_empty() {
        out.push(
            t(Msg::PluginHooksUntrusted {
                count: untrusted_plugins.len(),
                names: &untrusted_plugins.join(", "),
            })
            .into_owned(),
        );
    }
    out
}

/// 现在有哪些装着的插件带着还没被信任的钩子。
///
/// 内容授权必须明确授予；旧的仅命令授权不顺延。
fn plugin_hook_notices() -> Vec<String> {
    let dirs = atomcode_coding::config::product_dirs_from_env();
    atomcode_capabilities::plugin::hook_trust::ensure_migrated(&dirs);
    let statuses = atomcode_capabilities::plugin::installed_plugin_hook_trust_status(&dirs);
    let notices = hook_status_notices(&statuses);
    // It stays so until somebody authorizes them; /plugin shows it.
    let state = notices.join("\n");
    let state = (!notices.is_empty()).then_some(state.as_str());
    if atomcode_coding::told_once::is_news(dirs.user(), "plugin-hooks", state) {
        notices
    } else {
        Vec::new()
    }
}

fn hook_status_notices(statuses: &[atomcode_capabilities::plugin::PluginHookTrust]) -> Vec<String> {
    use atomcode_i18n::product::{t, Msg};
    let pending = statuses
        .iter()
        .filter(|status| !status.trusted && !status.hash.starts_with("invalid:"))
        .count();
    let incompatible = statuses
        .iter()
        .filter(|status| status.hash.starts_with("invalid:"))
        .count();
    let mut out = Vec::new();
    if pending > 0 {
        out.push(
            t(Msg::PluginHooksUntrusted {
                count: pending,
                names: "",
            })
            .into_owned(),
        );
    }
    if incompatible > 0 {
        out.push(
            t(Msg::PluginHooksIncompatible {
                count: incompatible,
            })
            .into_owned(),
        );
    }
    out
}

/// 这一趟启动,开场要说的全部。
///
/// **一个函数而不是调用点上一串嵌套的合并**,理由就是 `warnings` 这个参数:
/// 它是必填的,所以把它漏掉是编译不过,而不是少画几行字。上一代默认屏正是
/// 在那条缝上丢掉三条启动提示的——没有任何一处会红。
///
/// 顺序:先「刚才发生了什么」(换了目录、配置没读全、会话被占用分叉了),
/// 再「这一趟的处境」([`launch_warnings`])。人先要知道前者。
fn startup_notices(
    resume_switch: Option<String>,
    config: Option<String>,
    session: Option<String>,
    warnings: Vec<String>,
) -> Option<String> {
    merge_startup_notices(
        merge_startup_notices(resume_switch, merge_startup_notices(config, session)),
        (!warnings.is_empty()).then(|| warnings.join("\n")),
    )
}

fn merge_startup_notices(
    config_notice: Option<String>,
    session_notice: Option<String>,
) -> Option<String> {
    match (config_notice, session_notice) {
        (Some(config), Some(session)) => Some(format!("{config}\n{session}")),
        (Some(config), None) => Some(config),
        (None, Some(session)) => Some(session),
        (None, None) => None,
    }
}

/// Host bootstrap only; local diagnostic/setup commands never call this.
///
/// For hosts with no screen, which wait for it: an unattended turn may push at
/// once and has nobody to retry. The screen does the same behind itself
/// (`atomcode::tui_git_auth`), since a keyring that does not answer would hold
/// it back for up to 35 seconds a key with nothing on display.
async fn load_saved_git_auth() -> Result<()> {
    let root = atomcode_coding::config::product_dirs_from_env()
        .user()
        .to_path_buf();
    let executable = std::env::current_exe()?;
    let loaded = tokio::task::spawn_blocking(move || {
        atomcode_auth::git_ssh::unlock_registered(&root, &executable)
    })
    .await;
    if !matches!(loaded, Ok(Ok(_))) {
        eprintln!("{}", t(Msg::CliSshAutomaticKeyLoadingFailedRun));
    }
    Ok(())
}

async fn async_main(
    process_start: std::time::Instant,
    worker_plan: atomcode::worker_threads::WorkerPlan,
    planned_in: std::time::Duration,
    mut parsed: Option<Cli>,
) {
    if let Some(code) = atomcode_auth::git_ssh::worker_exit_code() {
        std::process::exit(code);
    }
    // Local desktop setup/diagnosis must precede logging, install bookkeeping
    // and pending upgrades. In particular, status and a failed permission probe
    // must not create a product tree. Parse the full CLI, not an argv substring
    // that could also be a prompt or an option value.
    if let Some(cli) = parsed.as_mut() {
        if !cli.images.is_empty() && !matches!(&cli.command, None | Some(Commands::Resume { .. })) {
            eprintln!("{}", t(Msg::CliAtomcodeErrorImageAppliesMainHeadless));
            std::process::exit(2);
        }
        // The early-dispatch subcommands (git-auth, browser, sessions, skill)
        // exit before the main flow's locale bootstrap runs: resolve here so
        // their wordings honor the configured language and brand.
        let early_scan = scan_config_pre();
        atomcode_config::i18n::set_brand(&early_scan.brand_name, &early_scan.oauth_provider_name);
        atomcode_coding::config::settle_dir_names(&atomcode_coding::config::product_dirs_from_env());
        atomcode_config::i18n::set_locale(atomcode_config::i18n::resolve_initial_locale(
            cli.lang.as_deref(),
            early_scan.language,
        ));
        let local_result = match cli.command.take() {
            Some(Commands::Browser(command)) => Some(browser_cmd::handle(command).await),
            Some(Commands::GitAuth(command)) => Some(git_auth_cmd::handle(command).await),
            Some(Commands::Model(command)) => Some(model_cmd::handle(command, cli.config.take())),
            Some(Commands::Usage {
                session: Some(id),
                json,
            }) => Some(sessions_cmd::usage(
                &atomcode_coding::config::product_dirs_from_env(),
                &id,
                json,
            )),
            Some(Commands::Usage {
                session: None,
                json,
            }) => Some(status_cmd::run(cli.config.take(), json).await),
            Some(Commands::Sessions(command)) => Some(sessions_cmd::handle(
                command,
                &atomcode_coding::config::product_dirs_from_env(),
            )),
            Some(Commands::Status { json: true }) => {
                Some(status_cmd::run(cli.config.take(), true).await)
            }
            Some(Commands::Skill(command)) => {
                std::process::exit(skill_cmd::run(command, cli.config.as_deref()));
            }
            command => {
                cli.command = command;
                None
            }
        };
        if let Some(result) = local_result {
            match result {
                Ok(()) => std::process::exit(0),
                Err(error) => {
                    eprintln!(
                        "{}",
                        t(Msg::CliAtomcodeError {
                            error: &error_report(&error).to_string()
                        })
                    );
                    std::process::exit(1);
                }
            }
        }
    }
    // Wire `tracing::` diagnostics to `<config_dir>/logs/atomcode.log` (file-only,
    // TUI-safe). Must run before anything that emits traces so nothing is lost.
    init_file_logging();
    atomcode::tui_upgrade::remember_running_installation();
    tracing::info!(
        running_version = VERSION,
        process_id = std::process::id(),
        "running atomcode build"
    );
    // Why this many workers — said here, where the log subscriber exists and
    // the level reaches the file. Said earlier it would have gone to a
    // dispatcher that was still a no-op, and at `debug` it would not have been
    // written down at all: so "why is this only using 3 cores" had no answer.
    tracing::info!(
        workers = worker_plan.workers,
        reason = ?worker_plan.reason,
        elapsed_ms = planned_in.as_millis() as u64,
        "tokio worker count"
    );
    // Detached upgrade-prep worker mode. The parent atomcode spawns a
    // subprocess with this env var set; that subprocess does one full
    // download + verify + `pending.json` write, then exits. Because the
    // subprocess is setsid'd (see `spawn_detached_upgrade_prep`), it
    // survives Ctrl+C / quit in the parent — which is the whole point,
    // since the previous in-process download was tied to the parent's
    // tokio runtime and got cancelled on any quick exit.
    if std::env::var(INTERNAL_PREPARE_UPGRADE_ENV).is_ok() {
        let code = run_prepare_upgrade_worker().await;
        std::process::exit(code);
    }

    // If this invocation is the `.bak` backup binary (left behind by a
    // previous upgrade), skip all upgrade bootstrapping. `apply_pending_upgrade`
    // would rewrite ourselves with the latest version and destroy the
    // rollback target; the whole point of keeping `.bak` is for the user
    // to be able to run / keep the old version. The only upgrade path
    // still reachable from a `.bak` launch is the explicit `/upgrade`
    // slash command inside the TUI — that's user-initiated and fine.
    let is_backup = is_running_as_backup();
    let dev_mode = is_dev_mode();

    // Bootstrap: if a prior session staged an upgrade, apply it NOW — before
    // we spin up tokio, the TUI, or any other heavy state. On success we
    // re-exec the new binary (Unix: same PID; Windows: child+exit). The user
    // sees one continuous "atomcode" invocation, just 100-300ms longer than
    // normal. On failure we log and carry on with the current binary; the
    // circuit-breaker in `apply_pending_upgrade` ensures a broken release
    // can't wedge this loop indefinitely.
    if !is_backup && !dev_mode {
        let stage_start = std::time::Instant::now();
        // Capture current version BEFORE applying upgrade, so we can pass it to the re-exec'd child
        let current_version = format!("v{}", env!("CARGO_PKG_VERSION"));
        match atomcode_updater::apply_pending_upgrade(&current_version) {
            Ok(Some(applied)) => {
                eprintln!(
                    "{}",
                    t(Msg::CliUpgrading {
                        version: &applied.version.to_string()
                    })
                );
                // Pass the CURRENT version (before upgrade) to the re-exec'd child so the TUI
                // can surface a welcome-screen confirmation exactly once.
                std::env::set_var(UPGRADED_FROM_ENV, &current_version);
                match atomcode_updater::re_exec_self(Some(&applied.exe)) {
                    Ok(_infallible) => unreachable!("re_exec_self returned Ok"),
                    Err(e) => {
                        eprintln!(
                            "{}",
                            t(Msg::CliUpgradeAppliedReExecFailedNew {
                                error: &e.to_string()
                            })
                        );
                        std::env::remove_var(UPGRADED_FROM_ENV);
                        std::process::exit(1);
                    }
                }
            }
            Ok(None) => {
                // Network checks and downloads belong to the detached stager
                // after startup. Only an already-staged local update may hold
                // up this launch; an unreachable mirror must not delay the UI.
            }
            Err(e) => {
                eprintln!(
                    "{}",
                    t(Msg::CliNotePendingUpgradeAppliedContinuingCurrent {
                        error: &e.to_string()
                    })
                );
            }
        }
        tracing::info!(
            target: "atomcode::startup",
            stage = "pending_upgrade",
            elapsed_ms = stage_start.elapsed().as_millis() as u64,
            total_ms = process_start.elapsed().as_millis() as u64,
            "startup stage completed"
        );
    } // end `if !is_backup`

    // Set a minimal pre-telemetry panic hook (replaced after telemetry init in run()).
    std::panic::set_hook(Box::new(|info| {
        write_crash_log(info);
        restore_terminal_if_tui();
        eprintln!(
            "{}",
            t(Msg::CliAtomcodeCrashed {
                info: &info.to_string()
            })
        );
        if let Some(location) = info.location() {
            eprintln!(
                "{}",
                t(Msg::CliAt {
                    file: &location.file().to_string(),
                    line: &location.line().to_string(),
                    column: &location.column().to_string()
                })
            );
        }
        eprintln!("{}", t(Msg::CliPleaseReportHttpsAtomgitComAtomgit));
    }));

    match run(process_start, parsed).await {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            restore_terminal_if_tui();
            eprintln!(
                "{}",
                t(Msg::CliAtomcodeError2 {
                    error: &error_report(&e).to_string()
                })
            );
            std::process::exit(1);
        }
    }
}

/// Apply an optional first-run seed, then validate only explicitly selected paths.
/// Default paths may remain absent for onboarding; metadata failures retain their cause.
fn prepare_config_file(
    config_path: &std::path::Path,
    explicit: bool,
    seed_source: Option<&std::path::Path>,
) -> Result<()> {
    match atomcode_config::config::Config::seed_user_config(config_path, seed_source) {
        atomcode_config::config::SeedOutcome::Seeded => {
            if let Some(src) = seed_source {
                eprintln!(
                    "{}",
                    t(Msg::CliSeedInitialized {
                        config_path: &config_path.display().to_string(),
                        src: &src.display().to_string()
                    })
                );
            }
        }
        atomcode_config::config::SeedOutcome::Invalid(e) => {
            eprintln!(
                "{}",
                t(Msg::CliWarningSeedConfigIgnoredValidConfig {
                    error: &e.to_string()
                })
            );
        }
        atomcode_config::config::SeedOutcome::IoError(e) => {
            eprintln!(
                "{}",
                t(Msg::CliWarningSeedConfigNotApplied {
                    error: &e.to_string()
                })
            );
        }
        // AlreadyConfigured / NoSource → nothing to do, stay quiet.
        _ => {}
    }

    if explicit {
        let exists = config_path.try_exists().map_err(|error| {
            anyhow::Error::new(error).context(
                t(Msg::CliFailedInspectConfigFile {
                    config_path: &config_path.display().to_string(),
                })
                .into_owned(),
            )
        })?;
        if !exists {
            anyhow::bail!(t(Msg::CliConfigFileNotFound {
                config_path: &config_path.display().to_string()
            }));
        }
    }
    Ok(())
}

fn config_seed_source(seed: Option<&std::path::Path>) -> Option<PathBuf> {
    seed.map(std::path::Path::to_path_buf).or_else(|| {
        std::env::var_os("ATOMCODE_SEED_CONFIG")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    })
}

/// The error chain as one line, each cause said once — and, when something
/// refused a write, where the data could live instead.
///
/// Not `{:#}`: an error that writes its cause into its own message and also
/// hands it on as `source()` (`SessionStoreError::Io`, `RuntimeStartError`)
/// comes out once per layer, and a person read the same "Permission denied"
/// three times without being told what to do about it.
fn error_report(error: &anyhow::Error) -> String {
    let mut said = String::new();
    for cause in error.chain() {
        let text = cause.to_string();
        if said.contains(&text) {
            continue;
        }
        if !said.is_empty() {
            said.push_str(": ");
        }
        said.push_str(&text);
    }
    // The library says which directory refused and whose it is; where else the
    // data may go is this host's to say, since the variable is its name. Only
    // for a refusal from the session store: a project file or a socket that was
    // refused is not fixed by moving the data.
    let store_denied = error.chain().any(|cause| {
        use atomcode_capabilities::session::SessionStoreError;
        let store = cause.downcast_ref::<SessionStoreError>().or_else(|| {
            cause
                .downcast_ref::<std::io::Error>()
                .and_then(|io| io.get_ref())
                .and_then(|inner| inner.downcast_ref::<SessionStoreError>())
        });
        matches!(
            store,
            Some(SessionStoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::PermissionDenied
        )
    });
    if store_denied {
        use atomcode_config::i18n::{t, Msg};
        said.push('\n');
        said.push_str(&t(Msg::ErrorDataDirElsewhere {
            how: &set_env_command(atomcode_config::distribution::HOME_ENV),
        }));
    }
    said
}

/// How to set `env` in the shell a person on this platform has open — the
/// default one, PowerShell, on Windows.
fn set_env_command(env: &str) -> String {
    if cfg!(windows) {
        format!("$env:{env}=\"<dir>\"")
    } else {
        format!("export {env}=<dir>")
    }
}

async fn run(process_start: std::time::Instant, parsed: Option<Cli>) -> Result<i32> {
    // Closing the terminal ends the process with no exit code running, a server
    // included; what it had started must not outlive it.
    #[cfg(unix)]
    atomcode_capabilities::tools::bash::kill_commands_on(&[libc::SIGHUP]);
    let _webui_relay = atomcode::webui_relay::ShutdownGuard;
    let _phone_relay = atomcode::tui_share::PhoneRelayGuard;
    // All total_ms values share the native-entry clock, including local upgrade setup.
    let run_start = process_start;
    // -- Pre-parse --lang to set locale BEFORE clap renders --help --
    // clap help text is generated during parse, so we must resolve
    // the locale first (from --lang flag, env vars, or config) so that
    // the i18n system is ready when clap calls our dynamic about/help closures.
    let pre_lang = scan_argv_for_lang();
    // Single pre-scan of the default config path: resolves language (for
    // locale) AND brand/oauth names (for --help placeholder substitution)
    // in one read + parse, not three independent scans.
    let pre_scan = scan_config_pre();
    let pre_locale =
        atomcode_config::i18n::resolve_initial_locale(pre_lang.as_deref(), pre_scan.language);
    atomcode_config::i18n::set_locale(pre_locale);

    // Build the clap Command with i18n-injected about/help text, then parse.
    // Check if --help or -h was requested by scanning argv.
    // If so, render the i18n-localised help via our custom Command and exit.
    if std::env::args_os()
        .skip(1)
        .any(|a| a == "--help" || a == "-h")
    {
        // --help renders BEFORE the authoritative Config load, so the brand
        // comes from the pre-scan (default config path + env) just for this
        // branch. The normal launch path does NOT call set_brand here — it
        // waits for the authoritative Config load in run() so --config
        // / --seed-config custom paths surface the real brand, not the
        // default-path pre-scan value.
        if let Err(page) = Cli::try_parse() {
            exit_with_parser_words(page);
        }
        // A `-h` that belongs to another argument's value: go on as usual.
    }

    // Reparse only to render a clap error or version with the locale settled.
    let mut cli = match parsed {
        Some(cli) => cli,
        None => Cli::try_parse().unwrap_or_else(|error| exit_with_parser_words(error)),
    };
    fold_resume_headless(&mut cli)?;
    // Headless startup can fail before the runtime is built. Keep its output
    // free of terminal restore escapes on those paths too.
    HEADLESS_MODE.store(
        cli.prompt.is_some() || cli.prompt_file.is_some(),
        Ordering::Relaxed,
    );
    let images = cli
        .images
        .iter()
        .map(|path| vision::load_headless_image(path))
        .collect::<Result<Vec<_>>>()?;

    if matches!(&cli.command, Some(Commands::AcpLogin)) {
        HEADLESS_MODE.store(true, Ordering::Relaxed);
        if !atomcode_auth::gateway_crypto::signer_available() {
            anyhow::bail!(t(Msg::CliCodingplanAuthenticationUnavailableBuild));
        }
        let path = cli.config.unwrap_or_else(Config::default_path);
        tokio::task::spawn_blocking(move || run_codingplan_core(&path, None, true)).await??;
        return Ok(0);
    }

    let headless = cli.prompt.is_some() || cli.prompt_file.is_some();
    if match &cli.command {
        None | Some(Commands::Resume { .. }) => headless,
        Some(Commands::Acp) => true,
        _ => false,
    } {
        load_saved_git_auth().await?;
    }
    if let Some(Commands::Cloud(cloud_cmd::CloudCli::Prepare { user_dir })) = &cli.command {
        return cloud_cmd::handle(cloud_cmd::CloudCli::Prepare {
            user_dir: user_dir.clone(),
        })
        .map(|()| 0);
    }
    // Launch-only override: inherited by deferred runtimes and reloads, never
    // written to config.toml. CLI takes precedence over an inherited env value.
    if cli.no_review {
        std::env::set_var("ATOMCODE_AUTO_REVIEW", "0");
    }
    let prompt_overrides = resolve_prompt_overrides(&cli)?;
    if cli.command.is_some()
        && (prompt_overrides.replace.is_some()
            || prompt_overrides.append.is_some()
            || cli.follow_up.is_some()
            || cli.follow_up_new_file.is_some())
    {
        anyhow::bail!(t(Msg::CliRootPromptFollowUpFlagsApply));
    }
    // OS schedulers do not inherit a terminal's custom product home. Resolve
    // that explicit host input before loading config, auth or session services.
    if let Some(Commands::Schedule(schedule_cmd::ScheduleCli::Run {
        store: Some(root), ..
    })) = &cli.command
    {
        if !root.is_absolute()
            || !matches!(
                root.file_name().and_then(|s| s.to_str()),
                Some("schedules" | "followups")
            )
        {
            anyhow::bail!(t(Msg::CliStoreAbsoluteSchedulesFollowupsDirectory));
        }
        let home = root
            .parent()
            .ok_or_else(|| anyhow::anyhow!(t(Msg::CliScheduleStoreNoProductDirectory)))?;
        std::env::set_var("ATOMCODE_HOME", home);
    }
    // Scheduled execution owns its configuration error boundary: admit a run
    // first so malformed config/provider startup failures receive a terminal
    // fact instead of exiting in the generic CLI bootstrap without history.
    if let Some(Commands::Schedule(sub @ schedule_cmd::ScheduleCli::Run { .. })) = &cli.command {
        HEADLESS_MODE.store(true, Ordering::Relaxed);
        return schedule_cmd::handle_schedule(sub.clone()).await;
    }

    // ── Askpass early exit ────────────────────────────────────────────────────
    // Handle `atomcode __askpass <prompt>` before ANY TUI/telemetry setup.
    // sudo/ssh invoke this helper synchronously; it must not spawn async
    // runtimes, connect to telemetry, or open a terminal.
    if let Some(Commands::Askpass { prompt }) = &cli.command {
        #[cfg(unix)]
        {
            use std::path::Path;
            let sock = std::env::var("ATOMCODE_ASKPASS_SOCK").ok();
            let token = std::env::var("ATOMCODE_ASKPASS_TOKEN").ok();
            match (sock, token) {
                (Some(s), Some(t)) => {
                    match atomcode::askpass::run_askpass(prompt, Path::new(&s), &t) {
                        Some(pw) => {
                            use std::io::Write;
                            print!("{pw}");
                            let _ = std::io::stdout().flush();
                            return Ok(0);
                        }
                        None => return Ok(1),
                    }
                }
                _ => return Ok(1),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = prompt;
            return Ok(1);
        }
    }
    // ── End askpass early exit ────────────────────────────────────────────────

    // `--tui --audit` / `--tui --demo` look at the screen alone: no config, no
    // provider, no session, no terminal.
    if cli.tui && cli.audit {
        let screen = atomcode_tui::launch::Screen {
            headless: Some((80, 24)),
            ..Default::default()
        };
        return Ok(match atomcode_tui::launch::audit(&screen).await {
            Ok(findings) if findings.is_empty() => {
                println!(
                    "{}",
                    t(Msg::CliCompositionConsistentEveryDeclaredRoleMatches)
                );
                0
            }
            Ok(findings) => {
                for finding in &findings {
                    let mark = if finding.defect { "✗" } else { "·" };
                    println!("{mark} {}", finding.text);
                }
                let defects = findings.iter().filter(|f| f.defect).count();
                if defects == 0 {
                    println!(
                        "{}",
                        t(Msg::CliNoDefectsNoteSAbove {
                            findings: &findings.len().to_string()
                        })
                    );
                    0
                } else {
                    1
                }
            }
            Err(why) => {
                eprintln!("{why}");
                1
            }
        });
    }
    if cli.tui && cli.demo {
        let size = crossterm::terminal::size().unwrap_or((100, 30));
        return Ok(match atomcode_tui::launch::demo(size).await {
            Ok(frame) => {
                print!("{frame}");
                0
            }
            Err(why) => {
                eprintln!("{why}");
                1
            }
        });
    }

    if cli.probe_terminal {
        let config_path = cli.config.clone().unwrap_or_else(Config::default_path);
        let ui_theme = Config::load(&config_path)
            .map(|config| config.ui.theme)
            .unwrap_or_default();
        return Ok(
            match atomcode_tui::theme::forced(
                screen_theme(cli.theme.as_deref(), ui_theme).as_deref(),
            ) {
                // The question is written to stdout and the answer read from the
                // terminal: redirected, the terminal never hears it, and the
                // report would say "did not answer" about a terminal that would
                // have. Say so instead of printing a wrong report.
                Ok(None) if !std::io::IsTerminal::is_terminal(&std::io::stdout()) => {
                    eprintln!("{}", t(Msg::CliProbeTerminalAsksTerminalItselfOutput));
                    2
                }
                Ok(theme) => {
                    print!("{}", atomcode_tui::surface::probe_report(theme));
                    0
                }
                Err(why) => {
                    eprintln!("{why}");
                    1
                }
            },
        );
    }

    let is_admin = atomcode_capabilities::process_utils::is_running_as_admin();

    // ── Telemetry init ────────────────────────────────────────────────────────
    // Load config early (before subcommand dispatch) so we can read the
    // [telemetry] section AND seed the offline verdict + note before any
    // tool/persona/provider assembly. Failure to load config is non-fatal;
    // telemetry will operate on defaults (enabled, built-in endpoint).
    let config_path_for_tel = cli.config.clone().unwrap_or_else(Config::default_path);
    let early_config = if config_path_for_tel.exists() {
        Config::load(&config_path_for_tel).ok()
    } else {
        None
    };
    let telemetry_cfg = early_config
        .as_ref()
        .map(|c| c.telemetry.clone())
        .unwrap_or_default();

    // Seed the offline verdict + note ONCE from config + env, before any tool/telemetry assembly.
    atomcode_config::config::offline::seed_offline_from_config(early_config.as_ref());
    let atomcode_dir = Config::config_dir();
    let cli_override = CliOverride {
        disabled: cli.no_telemetry,
    };
    let resolved = resolve(
        telemetry_cfg.enabled,
        telemetry_cfg.endpoint.as_deref(),
        &cli_override,
        atomcode_dir.clone(),
        &ProcessEnv,
        atomcode_config::config::offline::is_offline_active(),
    );

    // First-run notice: only show when telemetry would be active.
    if resolved.state.is_enabled() {
        if let Ok(true) = notice::should_show_and_mark(&resolved.atomcode_dir) {
            eprintln!(
                "{}",
                atomcode_config::i18n::t(atomcode_config::i18n::Msg::TelemetryNotice)
            );
        }
    }

    let telemetry = Telemetry::init(resolved.clone(), env!("CARGO_PKG_VERSION").into());
    install_panic_hook(telemetry.clone());

    // Emit install_completed if this is the first launch after a referral install
    telemetry
        .maybe_emit_install_completed(&resolved.atomcode_dir)
        .await;
    // ── End telemetry init ────────────────────────────────────────────────────

    if matches!(
        &cli.command,
        None | Some(
            Commands::Resume { .. }
                | Commands::Login
                | Commands::Codingplan
                | Commands::Webui { .. }
                | Commands::Daemon { .. }
                | Commands::Acp
        )
    ) {
        // Optional local integration must never block or fail the coding session.
        let _ = cloud_cmd::preinstall();
    }

    // Handle subcommands. Most are self-contained (`handle_command` runs
    // and exits); `Login` (and its hidden alias `Codingplan`) run the
    // full OAuth + CodingPlan setup flow and then fall through to the
    // TUI.

    let force_verbose = false;
    // Capture the resume intent BEFORE the dispatch below moves `cli.command`.
    // `--resume`/`--continue` are plain flags; the `resume` subcommand is NOT a
    // terminal command — it falls through to the normal TUI/headless launch with
    // this selector applied (see the launch flow).
    let resume_selector: Option<ResumeSelector> = if let Some(sel) = cli.resume.clone() {
        Some(ResumeSelector::Specific(sel))
    } else if let Some(Commands::Resume { session, .. }) = &cli.command {
        Some(match session {
            Some(s) => ResumeSelector::Specific(s.clone()),
            None => ResumeSelector::Latest,
        })
    } else if cli.continue_last {
        Some(ResumeSelector::Latest)
    } else {
        None
    };
    if let Some(cmd) = cli.command {
        match cmd {
            Commands::Import { json, apply, yes } => {
                HEADLESS_MODE.store(true, Ordering::Relaxed);
                let exit_code = run_import_command(json, apply, yes, cli.config.as_deref()).await;
                telemetry
                    .shutdown(std::time::Duration::from_millis(500))
                    .await;
                return Ok(exit_code);
            }

            // Not a terminal command: fall through to the TUI/headless launch with
            // `resume_selector` already captured above (interactive by default; add
            // `-p` to run headless resumed).
            Commands::Resume { .. } => {}
            Commands::Login | Commands::Codingplan => {
                // Unified login flow: OAuth (if needed) → claim → fetch
                // models → register providers → fetch status. Falls
                // through to TUI startup regardless of outcome. On
                // success the freshly saved config.toml is picked up by
                // `Config::load` further down. On failure the TUI opens
                // in onboarding mode (no providers) so the user can
                // retry via `/login` without re-launching the binary.
                // Emits open_atomcode (mode=headless) then take_codingplan
                // (emitted internally by run_codingplan_core via coding_plan::run).
                HEADLESS_MODE.store(true, Ordering::Relaxed);
                let repo = atomcode_telemetry::detect_repo_origin(
                    &std::env::current_dir().unwrap_or_default(),
                );
                telemetry.set_account_id(
                    auth::get_stored_auth(atomcode_coding::config::product_dirs_from_env().user())
                        .map(|a| a.user.id.to_string()),
                );
                let scope_ctx = CurrentContext {
                    repo_origin: Some(repo),
                    mode: Some(SessionMode::Headless),
                    ..CurrentContext::current()
                };
                // Emit the open event inside the async task-local scope — this
                // is a cheap, non-blocking mpsc send.
                let dsp = cli.dangerously_skip_permissions;
                let tel_for_event = telemetry.clone();
                CurrentContext::scope(scope_ctx.clone(), || async move {
                    tel_for_event.track(Event::OpenAtomcode {
                        dangerously_skip_permissions: dsp,
                    });
                })
                .await;
                // The OAuth + claim flow is fully synchronous and builds a
                // `reqwest::blocking` client, which stands up its own tokio
                // runtime. Running it directly on an async worker thread panics
                // when that inner runtime is dropped ("Cannot drop a runtime in
                // a context where blocking is not allowed"). Move it onto a
                // dedicated blocking thread — the same convention the plugin
                // bootstrap uses — and re-establish the telemetry task-local
                // there, since spawn_blocking threads don't inherit it.
                let outcome = {
                    let telemetry = telemetry.clone();
                    tokio::task::spawn_blocking(move || {
                        CurrentContext::scope_blocking(scope_ctx, || {
                            run_codingplan_core(&Config::default_path(), Some(&telemetry), false)
                        })
                    })
                    .await
                    .unwrap_or_else(|e| {
                        Err(anyhow::anyhow!(t(Msg::CliCodingplanLoginTaskFailed {
                            error: &e.to_string()
                        })))
                    })
                };
                match outcome {
                    Ok(report) => {
                        print!("{}", report);
                    }
                    Err(e) => {
                        eprintln!(
                            "{}",
                            t(Msg::CliLoginSetupFailed {
                                error: &format!("{:#}", e)
                            })
                        );
                    }
                }
                println!("{}", t(Msg::CliStarting));
                HEADLESS_MODE.store(false, Ordering::Relaxed);
                // Fall through to TUI startup below
            }
            Commands::Lsp(command) => {
                HEADLESS_MODE.store(true, Ordering::Relaxed);
                let result = lsp_cmd::run(
                    command,
                    &config_path_for_tel,
                    resolve_working_dir(cli.dir.clone()),
                )
                .await;
                telemetry
                    .shutdown(std::time::Duration::from_millis(500))
                    .await;
                return result.map(|()| 0);
            }
            Commands::Daemon {
                port,
                client,
                idle_timeout,
                no_auth,
            } => {
                HEADLESS_MODE.store(true, Ordering::Relaxed);
                // `$ATOMCODE_SESSIONS_DIR` — same knob the Android host uses to keep
                // one history with the app. Read where the host resolves its
                // directories (`product_dirs_from_env`), not pinned here: a
                // process-global would also move every other runtime's sessions root.
                eprintln!(
                    "{}",
                    t(Msg::CliStartingAtomcodeDaemonPort {
                        port: &port.to_string()
                    })
                );
                eprintln!("{}", t(Msg::CliPressCtrlCStop));
                // Run the bundled server IN-PROCESS (same `run_server` the webui uses),
                // instead of re-exec'ing into a separate `atomcode-daemon` binary that
                // may not be installed. This is an equivalent daemon entrypoint to the
                // standalone `atomcode-daemon` binary. Authentication is enabled by
                // default; `--no-auth` explicitly disables it in both entrypoints.
                let idle = idle_timeout
                    .or_else(|| {
                        std::env::var("ATOMCODE_DAEMON_IDLE_TIMEOUT")
                            .ok()
                            .and_then(|s| s.parse().ok())
                    })
                    .unwrap_or(30 * 60);
                let startup_mode = match client.as_deref() {
                    Some("vscode") => atomcode_telemetry::SessionMode::Vscode,
                    Some("jetbrains") => atomcode_telemetry::SessionMode::Jetbrains,
                    Some("webui") => atomcode_telemetry::SessionMode::Webui,
                    Some("atomcode-air") => atomcode_telemetry::SessionMode::AtomcodeAir,
                    _ => atomcode_telemetry::SessionMode::Ide,
                };
                let (webui_tokens, daemon_token_file) = atomcode_daemon::resolve_daemon_auth(
                    no_auth,
                    std::env::var("ATOMCODE_DAEMON_TOKEN").ok(),
                );
                if no_auth {
                    eprintln!("{}", t(Msg::CliWarningDaemonAuthenticationDisabledAllApi));
                }
                let res = atomcode_daemon::run_server(atomcode_daemon::ServerOpts {
                    host: "127.0.0.1".to_string(),
                    port,
                    cli_override: CliOverride {
                        disabled: cli.no_telemetry,
                    },
                    idle_timeout_secs: idle,
                    startup_mode,
                    webui_tokens,
                    quiet: false,
                    working_dir_override: None,
                    prebound_listener: None,
                    owner_shutdown: None,
                    app_user_id: None,
                    daemon_token_file,
                })
                .await;
                telemetry
                    .shutdown(std::time::Duration::from_millis(500))
                    .await;
                if let Err(e) = res {
                    eprintln!(
                        "{}",
                        t(Msg::CliFatalDaemonServerError {
                            error: &format!("{:#}", e)
                        })
                    );
                    return Ok(1);
                }
                return Ok(0);
            }
            Commands::Webui {
                port,
                host,
                no_open,
                local,
                install_service,
                uninstall_service,
                service_status,
                resident_launch,
            } => {
                HEADLESS_MODE.store(true, Ordering::Relaxed);
                use atomcode::webui_service;
                let resident_port = port
                    .or_else(webui_service::installed_port)
                    .unwrap_or(atomcode_config::distribution::WEBUI_PORT);
                if resident_launch {
                    let exe = std::env::current_exe()?;
                    // A `Run` entry carries no environment: the service binary
                    // sits inside the product directory it belongs to.
                    let home = webui_service::home_of(&exe).unwrap_or_else(|| {
                        atomcode_coding::config::product_dirs_from_env()
                            .user()
                            .to_path_buf()
                    });
                    return Ok(
                        match webui_service::spawn_resident(&exe, resident_port, &home) {
                            Ok(()) => 0,
                            Err(error) => {
                                tracing::error!(target: "atomcode::webui", %error, "resident webui failed to start");
                                1
                            }
                        },
                    );
                }
                if service_status {
                    println!("{}", webui_service::status(resident_port).await);
                    return Ok(0);
                }
                if uninstall_service {
                    return Ok(match webui_service::uninstall().await {
                        Ok(message) => {
                            eprintln!("{message}");
                            0
                        }
                        Err(error) => {
                            eprintln!("{error:#}");
                            1
                        }
                    });
                }
                // Fail before binding a port and opening a browser: without the
                // assets every page would be a 404, and the cause is a build
                // step, not anything the running server can recover from.
                if !atomcode_daemon::webui::is_built() {
                    eprint!("{}", atomcode_daemon::webui::not_built_help());
                    return Ok(1);
                }
                let config =
                    atomcode::webui_relay::load_config(&config_path_for_tel, cli.config.is_some())?;
                let (host, port) = atomcode::webui_relay::bind_options(&config.webui, host, port);
                let resident_host = matches!(host.as_str(), "127.0.0.1" | "localhost");
                let loopback = atomcode::webui_relay::is_loopback(&host);
                let resident_port = port.requested().unwrap_or(resident_port);
                if install_service {
                    if !loopback {
                        eprintln!(
                            "{}",
                            atomcode_i18n::product::t(
                                atomcode_i18n::product::Msg::WebuiServiceLoopbackOnly
                            )
                        );
                        return Ok(2);
                    }
                    return Ok(
                        match webui_service::install(resident_port, !no_open).await {
                            Ok(message) => {
                                eprintln!("{message}");
                                0
                            }
                            Err(error) => {
                                eprintln!("{error:#}");
                                1
                            }
                        },
                    );
                }
                // A resident server is already up: open it and leave, so this
                // terminal can be closed. Exposing to a network is a different
                // request and still gets a foreground server of its own.
                if resident_host {
                    if let Some(resident) = webui_service::discover(resident_port).await {
                        eprintln!("{}", resident.open(!no_open));
                        if !local && atomcode_config::endpoints::relay_enabled() {
                            eprintln!("{}", webui_service::resident_no_relay_hint());
                        }
                        return Ok(0);
                    }
                }
                let launched = atomcode::webui_relay::launch(
                    &host,
                    port,
                    atomcode_daemon::WebuiPage::new(false, cli.festive.as_deref()),
                    !no_open,
                    !local && host == "127.0.0.1",
                )
                .await;
                let msg = launched.message;
                eprintln!("{msg}");
                if loopback && atomcode_daemon::webui_port().is_some() {
                    eprintln!("{}", webui_service::foreground_hint());
                }
                // Nothing is listening: say so and exit non-zero. Waiting on
                // Ctrl+C anyway is what left a launcher script piling up idle
                // `atomcode webui` processes, none of them serving, with no
                // exit code to tell it the start had failed.
                let code = if atomcode_daemon::webui_port().is_none() {
                    tracing::error!(target: "atomcode::webui", "atomcode webui exiting: the server did not start");
                    1
                } else {
                    // Serve until Ctrl+C or until the server stops on its own.
                    // A process started without a console (a hidden window, a
                    // script) may not be able to listen for Ctrl+C at all; that
                    // is logged and the server keeps running rather than the
                    // process taking the failure for a Ctrl+C and quitting.
                    let ctrl_c = async {
                        if let Err(error) = tokio::signal::ctrl_c().await {
                            tracing::warn!(target: "atomcode::webui", %error, "cannot listen for Ctrl+C; serving until the server stops");
                            std::future::pending::<()>().await;
                        }
                    };
                    let stopped = async {
                        while atomcode_daemon::webui_port().is_some() {
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        }
                    };
                    tokio::select! {
                        _ = ctrl_c => {
                            atomcode::webui_relay::stop();
                            tracing::info!(target: "atomcode::webui", "atomcode webui exiting: Ctrl+C");
                            0
                        }
                        _ = stopped => {
                            atomcode::webui_relay::stop();
                            tracing::error!(target: "atomcode::webui", "atomcode webui exiting: the server stopped");
                            eprintln!(
                                "{}",
                                atomcode_config::i18n::t(
                                    atomcode_config::i18n::Msg::WebuiServerStopped
                                )
                            );
                            1
                        }
                    }
                };
                telemetry
                    .shutdown(std::time::Duration::from_millis(500))
                    .await;
                return Ok(code);
            }
            Commands::Telemetry { action } => {
                HEADLESS_MODE.store(true, Ordering::Relaxed);
                let config_file_path = Config::default_path();
                match action {
                    TelemetryAction::Status => {
                        telemetry_cmd::status(&atomcode_dir, &telemetry_cfg)?
                    }
                    TelemetryAction::Enable => telemetry_cmd::enable(&config_file_path)?,
                    TelemetryAction::Disable => {
                        telemetry_cmd::disable(&config_file_path, &telemetry).await?
                    }
                    TelemetryAction::Dump { last, pretty } => {
                        telemetry_cmd::dump(&atomcode_dir, last, pretty)?
                    }
                    TelemetryAction::Clear => telemetry_cmd::clear(&atomcode_dir)?,
                    TelemetryAction::Recover => telemetry_cmd::recover(&atomcode_dir)?,
                }
                // Flush telemetry before exiting.
                telemetry
                    .shutdown(std::time::Duration::from_millis(500))
                    .await;
                return Ok(0);
            }
            Commands::Setup {
                force,
                check,
                install,
                yes,
            } => {
                HEADLESS_MODE.store(true, Ordering::Relaxed);
                let exit_code = run_setup_command(
                    force,
                    check,
                    install.as_deref(),
                    yes,
                    cli.config.clone().unwrap_or_else(Config::default_path),
                )
                .await;
                telemetry
                    .shutdown(std::time::Duration::from_millis(500))
                    .await;
                return Ok(exit_code);
            }
            Commands::Acp => {
                // stdout is the ACP JSON-RPC channel — no banner or diagnostic output here.
                HEADLESS_MODE.store(true, Ordering::Relaxed);
                let config_path = cli.config.clone().unwrap_or_else(Config::default_path);
                let seed_source = config_seed_source(cli.seed_config.as_deref());
                prepare_config_file(&config_path, cli.config.is_some(), seed_source.as_deref())?;
                let explicit_config = cli.config.is_some();
                let provider = cli.provider.clone();
                let model = cli.model.clone();
                let auto_approve = cli.dangerously_skip_permissions;
                let (login_path, dirs) = (
                    config_path.clone(),
                    atomcode_coding::config::product_dirs_from_env(),
                );
                let mut engine = atomcode::acp::engine::EngineConfig::from_coding_config(
                    atomcode_coding::CodingAgentConfig::new(
                        "",
                        "",
                        "",
                        resolve_working_dir(cli.dir.clone()),
                        dirs.clone(),
                    ),
                )
                .with_session_settings(move |cwd| {
                    let mut config = match std::fs::metadata(&config_path) {
                        Ok(_) => Config::load(&config_path).map_err(|_| {
                            anyhow::anyhow!(t(Msg::CliInvalidAcpConfiguration {
                                config_path: &config_path.display().to_string()
                            }))
                        })?,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::NotFound && !explicit_config =>
                        {
                            Config::default()
                        }
                        Err(error) => return Err(error.into()),
                    };
                    apply_cli_runtime_overrides(
                        &mut config,
                        provider.as_deref(),
                        model.as_deref(),
                    )?;
                    let onboarding =
                        provider.is_none() && model.is_none() && config.logical_models().is_empty();
                    let (engine, options) =
                        acp_session_settings(config, cwd, provider.as_deref(), auto_approve);
                    Ok((engine.with_codingplan_onboarding(onboarding), options))
                });
                if atomcode_auth::gateway_crypto::signer_available() {
                    engine = engine.with_authentication(
                        atomcode::acp::authentication::Authentication::new(
                            std::env::current_exe()?,
                            login_path,
                            dirs.user().to_owned(),
                        ),
                    );
                }
                return atomcode::acp::serve_stdio(atomcode::acp::AcpServeOptions {
                    engine: Some(engine),
                    provider_factory: Some(atomcode_daemon::coding_provider_factory()),
                    auto_approve,
                    ..Default::default()
                })
                .await
                .map(|_| 0);
            }
            Commands::Schedule(sub) => {
                // Handled here (not via the generic `other` arm) so the executor's
                // exit code survives: `schedule run` returns 0/1/130 and the OS
                // scheduler keys failure detection on it. The generic arm collapses
                // every Ok to 0, which would report every scheduled run as success.
                HEADLESS_MODE.store(true, Ordering::Relaxed);
                let code = schedule_cmd::handle_schedule(sub).await?;
                telemetry
                    .shutdown(std::time::Duration::from_millis(500))
                    .await;
                return Ok(code);
            }
            other => {
                let result = handle_command(other, &telemetry, cli.config.as_deref())
                    .await
                    .map(|_| 0);
                // Flush any events emitted by the subcommand (e.g. login_success)
                // before the process exits. Bounded by the same 500ms budget as
                // other exit paths.
                telemetry
                    .shutdown(std::time::Duration::from_millis(500))
                    .await;
                return result;
            }
        }
    }

    // Launch the main coding agent (TUI or headless).
    let config_path = cli.config.clone().unwrap_or_else(Config::default_path);
    // Whether someone used this machine before — asked before anything below can
    // seed or write a configuration. A fresh install is not told what changed
    // in a release it never lived through (`atomcode::tui_changelog`).
    let had_config = config_path.exists();

    // FIRST-RUN seed for offline / managed deploys (e.g. a government intranet
    // that ships a bundled default config): if the user has no config yet and a
    // `--seed-config <path>` (or `ATOMCODE_SEED_CONFIG` env) source is given, copy
    // it into place once. No-op when a config already exists, so it's safe for the
    // launcher to always pass. Any failure is non-fatal → normal onboarding.
    let seed_source = config_seed_source(cli.seed_config.as_deref());
    prepare_config_file(&config_path, cli.config.is_some(), seed_source.as_deref())?;

    let config_load_start = std::time::Instant::now();
    let (mut config, config_startup_notice) = if config_path.exists() {
        match Config::load_with_diagnostics(&config_path) {
            Ok((config, warnings)) if warnings.is_empty() => (config, None),
            Ok((config, warnings)) => {
                let warning_list = warnings
                    .iter()
                    .map(|warning| format!("  - {warning}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let notice = t(Msg::CliSomeSettingsNotInEffect {
                    config_path: &config_path.display().to_string(),
                    warning_list: &warning_list.to_string(),
                })
                .into_owned();
                eprintln!(
                    "{}",
                    t(Msg::CliWarning {
                        notice: &notice.to_string()
                    })
                );
                (config, Some(notice))
            }
            Err(error) => {
                let notice = t(Msg::CliFailedLoadUsingDefaultConfiguration {
                    config_path: &config_path.display().to_string(),
                    error: &error.to_string(),
                })
                .into_owned();
                eprintln!(
                    "{}",
                    t(Msg::CliWarning {
                        notice: &notice.to_string()
                    })
                );
                (Config::default(), Some(notice))
            }
        }
    } else {
        // No config yet — TUI Welcome screen will guide first-run setup
        (Config::default(), None)
    };
    tracing::info!(
        target: "atomcode::startup",
        stage = "config_load",
        elapsed_ms = config_load_start.elapsed().as_millis() as u64,
        total_ms = run_start.elapsed().as_millis() as u64,
        "startup stage completed"
    );
    atomcode_config::proxy::apply_process_proxy_config(&config.network.proxy);
    atomcode_config::proxy::set_model_proxy(&config.network.model_proxy);

    // ── i18n locale ──
    // Locale was already pre-resolved above (before clap parse) so --help
    // could be localised. Re-resolve with the full config (which may specify
    // a language key) to honour config-over-env priority.
    if config.language.is_some() {
        let locale =
            atomcode_config::i18n::resolve_initial_locale(cli.lang.as_deref(), config.language);
        atomcode_config::i18n::set_locale(locale);
    }

    // ── i18n brand/OAuth names ──
    // Settle the distribution's brand + OAuth provider display names into the
    // i18n placeholder cache BEFORE any `t()` render, so the first visible
    // string (e.g. the Welcome banner) already shows the configured brand.
    // Idempotent (`OnceLock` keeps the first value); a mid-session `/reload`
    // does NOT flip the brand, matching `theme`'s startup-only semantics.
    atomcode_config::i18n::set_brand(&config.ui.brand_name, &config.ui.oauth_provider_name);
    atomcode_coding::config::settle_dir_names(&atomcode_coding::config::product_dirs_from_env());

    // ── Plugin marketplace bootstrap + post-upgrade refresh ──
    //
    // Two best-effort hooks (auto-install default skills marketplace
    // on first startup, `git pull` every installed marketplace after a
    // self-upgrade) used to fire here synchronously, blocking the
    // input box for 1–3s on a warm path (and 5–10s on first clone).
    // Both now run as a detached `spawn_blocking` from inside
    // the screen after the skill registry is constructed —
    // see lib.rs near `spawn_plugin_bootstrap`. Newly-installed skills
    // are picked up by a `skill_registry.reload()` + wake pulse the
    // background task fires on completion, so the slash menu refreshes
    // without a restart.

    apply_cli_runtime_overrides(&mut config, cli.provider.as_deref(), cli.model.as_deref())?;

    // Mutable: a `resume <id>` whose session lives in another project adopts that
    // session's own directory below (Plan A).
    let mut working_dir = resolve_working_dir(cli.dir.clone());
    // Set when a cross-project resume switched `working_dir`. Surfaced as a durable
    // in-band TUI notice (stderr alone is cleared by the alternate screen), so the
    // implicit cwd change — and the target project's hooks/MCP now in effect — is
    // loud, not silent.
    let mut resume_switch_notice: Option<String> = None;

    // Determine if we're running in headless mode BEFORE loading MCP.
    // Headless mode requires MCP tools immediately; TUI can load them in background.
    let is_headless = cli.prompt.is_some() || cli.prompt_file.is_some();
    let tool_access = ToolAccess::from_flags(cli.no_tools, cli.read_only);
    if !is_headless {
        atomcode_tui::surface::validate_interactive_io()?;
    }
    // The screen has a handler of its own.
    #[cfg(unix)]
    if is_headless {
        atomcode_capabilities::tools::bash::kill_commands_on(&[libc::SIGINT, libc::SIGTERM]);
    }

    // Continue the previous session only when the user explicitly opts
    // in via `-c` / `--continue`. Bare `atomcode` starts a fresh
    // session — no auto-resume, no scrollback replay. Users who want to
    // pick a specific older session can still use `/resume` inside the
    // TUI.
    let resume_session_id = match &resume_selector {
        Some(ResumeSelector::Specific(sel)) => {
            // Fast path: scan only this project's bucket first (nearly every
            // session lives in the bucket that hashes from its working dir). Fall
            // back to the full in-project scan on a miss — that catches a legacy
            // session parked in a different bucket for this same directory.
            let mut resolved = resolve_in_catalog(
                &atomcode_daemon::legacy_convert::catalog_for_bucket(&working_dir)?,
                sel,
            );
            if resolved.is_none() {
                resolved = resolve_in_catalog(
                    &atomcode_daemon::legacy_convert::catalog_for_project(&working_dir)?,
                    sel,
                );
            }
            match resolved {
                Some(id) => Some(id),
                // Not in THIS project — a session is anchored to its own directory,
                // so look across every project and adopt that directory (Plan A),
                // instead of erroring with a generic "check -C". The global scan
                // only runs on this miss path, never on a normal in-project resume.
                None => {
                    let scan = atomcode_capabilities::session::SessionManager::scan_catalog(
                        &atomcode_capabilities::session::SessionManager::sessions_root(
                            &atomcode_coding::config::product_dirs_from_env(),
                        ),
                    );
                    let entries = resume_candidates(scan.entries, sel);
                    match resolve_resume_elsewhere(&entries, sel, |p| p.is_dir()) {
                        // Found by the raw catalog after all, and it is this
                        // project's own — a fork the in-project views collapsed
                        // away. Nothing to switch to.
                        ResumeElsewhere::SwitchTo { id, dir } if dir == working_dir => Some(id),
                        ResumeElsewhere::SwitchTo { id, dir } => {
                            let notice = t(Msg::CliResumedSessionAnotherProjectWorkingDirectory {
                                dir: &dir.display().to_string(),
                                working_dir: &working_dir.display().to_string(),
                            })
                            .into_owned();
                            eprintln!("{BIN_NAME}: {notice}");
                            resume_switch_notice = Some(notice);
                            working_dir = dir;
                            Some(id)
                        }
                        ResumeElsewhere::DirMissing { dir } => {
                            anyhow::bail!(t(Msg::CliSessionBelongsWhichLongerExistsCd {
                                sel: &format!("{:?}", sel),
                                dir: &dir.display().to_string()
                            }))
                        }
                        ResumeElsewhere::NotFound => {
                            anyhow::bail!(t(Msg::CliSessionMatchesIdNameAnyProject {
                                sel: &format!("{:?}", sel),
                                bin_name: &BIN_NAME.to_string()
                            }))
                        }
                    }
                }
            }
        }
        Some(ResumeSelector::Latest) => {
            // Fast path: this project's bucket only — avoids the full cross-project
            // walk on every `-c`. Fall back to the full in-project scan only when
            // the bucket has nothing resumable (e.g. a legacy session parked in a
            // different bucket for this same directory).
            //
            // A background review is newer than the conversation that started
            // it, and is not what "continue" means: it is left out.
            let from_bucket = atomcode_daemon::legacy_convert::catalog_for_bucket(&working_dir)?
                .into_iter()
                .find(|entry| {
                    entry.has_conversation()
                        && !entry.delegated()
                        && entry.working_directory_available()
                })
                .map(|entry| entry.id);
            match from_bucket {
                Some(id) => Some(id),
                None => atomcode_daemon::legacy_convert::catalog_for_project(&working_dir)?
                    .into_iter()
                    .find(|entry| {
                        entry.has_conversation()
                            && !entry.delegated()
                            && entry.working_directory_available()
                    })
                    .map(|entry| entry.id),
            }
        }
        None => None,
    };

    // The native runtime builds its own provider + tools from
    // config, so the `tool_registry`/`tool_context` assembled above are no longer
    // wired to an agent loop; they remain constructed (unchanged lifetime) pending
    // a follow-up cleanup.
    let mut runtime_cfg = runtime_config_from(
        &config,
        &working_dir,
        cli.provider.as_deref(),
        Some(telemetry.clone()),
        cli.dangerously_skip_permissions,
        // Interactive (TUI) ⇒ approvals park until answered; headless (`-p`) keeps the
        // fail-closed timeout so an unanswered approval can't park the run forever.
        !is_headless,
    );
    runtime_cfg.prompt_overrides = prompt_overrides.clone();
    runtime_cfg.require_approval_hook = cli.require_approval_hook;
    if cli.read_only {
        // A configured `default_mode = "auto"` would approve reading `.env` and the like.
        runtime_cfg.initial_mode = atomcode_coding::RuntimeMode::Build;
    }
    runtime_cfg.next_prompt_suggestions = !is_headless;
    // The TUI shows the turn a background completion starts; `-p` exits at its
    // first turn terminal, so there the model must wait with `bash_poll`.
    runtime_cfg.background_wakeups = !is_headless;
    let provider_bootstrap = if is_headless {
        atomcode_coding::ProviderBootstrap::Required
    } else {
        interactive_provider_bootstrap(&runtime_cfg)
    };
    let runtime_start = std::time::Instant::now();
    let mut trust_notice = None;
    // One screen and one runtime owner. Older classic inputs remain readable,
    // but never select a second frontend or a fallback runtime.
    if !is_headless {
        // Said once: the setting stays in the file and changes nothing.
        let classic = config.ui.screen == atomcode_config::config::Screen::Classic;
        if atomcode_coding::told_once::is_news(
            atomcode_coding::config::product_dirs_from_env().user(),
            "classic-screen",
            classic.then_some("retired"),
        ) {
            eprintln!(
                "{}",
                atomcode_config::i18n::t(atomcode_config::i18n::Msg::ClassicScreenRetired)
            );
        }
        if !atomcode_tui::surface::console_speaks_ansi() {
            anyhow::bail!(
                "{}",
                atomcode_config::i18n::t(atomcode_config::i18n::Msg::AnsiTerminalRequired)
            );
        }
        if !cli.no_tools {
            let theme = screen_theme(cli.theme.as_deref(), config.ui.theme);
            match trust_picker::open(
                &working_dir,
                &runtime_cfg.dirs,
                &config.skills.extra_dirs,
                theme.as_deref(),
            )? {
                trust_picker::Opened::Quit => return Ok(0),
                trust_picker::Opened::Go(notice) => trust_notice = notice,
            }
        }
    }
    let tui_front_end = (!is_headless).then(atomcode_coding::front_end::FrontEnd::new);
    // Bound to the background sessions once the screen is up (`tui_front::run`);
    // until then — and on any other screen — `code_review` runs inline.
    let review_home = atomcode::background::ReviewHome::new();
    let (native_runtime, native_coding_cfg, continued_session) = spawn_native_cli_runtime(
        &runtime_cfg,
        resume_session_id,
        provider_bootstrap,
        cli.ephemeral,
        tool_access,
        !is_headless,
        // TUI-only: the interactive checkpoint replaces the hard round-cap
        // error. Headless (`-p`) keeps the fail-closed hard error (no picker).
        !is_headless,
        tui_front_end.clone(),
        Some(&review_home),
    )
    .await?;
    if let Some(path) = &cli.follow_up_new_file {
        use anyhow::Context;
        let file = std::fs::File::open(path).context(t(Msg::CliCannotOpenFollowUpSpecification))?;
        use std::io::Read;
        let mut bytes = Vec::new();
        file.take(128 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 128 * 1024 {
            anyhow::bail!(t(Msg::CliFollowUpSpecificationExceedsKib));
        }
        let json = String::from_utf8(bytes).context(t(Msg::CliFollowUpSpecificationUtf))?;
        native_runtime
            .handle
            .follow_up(None, format!("new {json}"))
            .await?;
    }
    if let Some(prompt) = &cli.follow_up {
        native_runtime
            .handle
            .follow_up(None, format!("set {prompt}"))
            .await?;
    }
    // The active session id (fresh or resumed) for the on-exit resume hint,
    // captured before the runtime is moved into the headless/TUI arms below.
    // `None` for an ephemeral run (no persisted session → nothing to resume).
    let active_session_id: Option<String> = native_runtime.session.as_ref().map(|s| s.id.clone());
    tracing::info!(
        target: "atomcode::startup",
        stage = "runtime_start",
        elapsed_ms = runtime_start.elapsed().as_millis() as u64,
        total_ms = run_start.elapsed().as_millis() as u64,
        "startup stage completed"
    );
    let session_startup_notice = continued_session
        .as_ref()
        .and_then(|session| {
            session
                .forked_from
                .as_deref()
                .map(|source_id| (source_id, session.id.as_str()))
        })
        .map(|(source_id, fork_id)| {
            atomcode_config::i18n::t(atomcode_config::i18n::Msg::SessionBusyForked {
                source_id,
                fork_id,
            })
            .into_owned()
        });
    // Cross-project resume notice rides on top so the switched working directory
    // is the first thing the user sees in the TUI.
    //
    // 这几句排在最后,因为它们说的是「这一趟启动的处境」,而上面那几句说的是
    // 「刚才发生了什么」—— 人先要知道后者。
    let startup_notice = startup_notices(
        resume_switch_notice,
        config_startup_notice,
        session_startup_notice,
        launch_warnings(
            cli.dangerously_skip_permissions,
            is_admin,
            atomcode_config::config::offline::is_offline_active(),
            &[],
        )
        .into_iter()
        .chain(trust_notice)
        .chain(plugin_hook_notices())
        .collect(),
    );
    // Tell interactive launches about a new release; headless runs never emit
    // screen-only release notices.
    // Last among the notices: it is news, not something wrong with this launch.
    let whats_new = (!is_headless).then(|| {
        atomcode::tui_changelog::Launch::decide(
            config.ui.whats_new,
            had_config,
            &Config::config_dir(),
        )
    });
    // Said at the welcome's foot and recorded when the welcome is drawn; with
    // nothing to say (a fresh install, telling turned off) it is recorded now.
    let whats_new = match whats_new {
        Some(news) if news.notice.is_some() => {
            // It already says which release this is: the "upgraded vA → vB" line
            // a restart from `/upgrade` would add is the same news twice.
            std::env::remove_var(UPGRADED_FROM_ENV);
            Some(news)
        }
        Some(quiet) => {
            quiet.told();
            None
        }
        None => None,
    };
    let (mut native_headless_runtime, mut native_tui_runtime) = if is_headless {
        (Some(native_runtime), None)
    } else {
        (None, Some((native_runtime, native_coding_cfg)))
    };

    // Resolve effective prompt: --prompt-file reads from disk; -p is inline.
    // clap's conflicts_with ensures `-p` and `--prompt-file` can't both be given.
    let effective_prompt: Option<String> = match (cli.prompt.as_ref(), cli.prompt_file.as_ref()) {
        (Some(p), None) => Some(p.clone()),
        (None, Some(path)) => match std::fs::read_to_string(path) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!(
                    "{}",
                    t(Msg::CliErrorFailedReadPromptFile {
                        path: &path.display().to_string(),
                        error: &e.to_string()
                    })
                );
                std::process::exit(2);
            }
        },
        (None, None) => None,
        (Some(_), Some(_)) => unreachable!("clap conflicts_with prevents this"),
    };

    // Build the session-scope context: repo_origin, mode.
    // session_id and account_id are managed on Telemetry directly via
    // set_session_id() / set_account_id(). Seed account_id from stored auth so
    // events from this session correlate to the user even before any explicit
    // login action this run; login()/logout() update it later as needed.
    // mode: Headless when a prompt is supplied (-p / --prompt-file);
    //       Tui when the user launches the interactive terminal UI.
    let repo = atomcode_telemetry::detect_repo_origin(
        &std::env::current_dir().unwrap_or_else(|_| working_dir.clone()),
    );
    telemetry.set_account_id(
        auth::get_stored_auth(atomcode_coding::config::product_dirs_from_env().user())
            .map(|a| a.user.id.to_string()),
    );
    let session_mode = if effective_prompt.is_some() {
        SessionMode::Headless
    } else {
        SessionMode::Tui
    };
    // Launch-level fallback: any telemetry emitted outside a mode-bearing
    // CurrentContext scope (e.g. an un-scoped spawned task) attributes to this
    // process mode instead of `null`. Per-scope mode still overrides it.
    telemetry.set_default_mode(Some(session_mode));
    // Bind telemetry to the continued session's id (if any). A fresh run needs
    // nothing here: the agent bootstraps telemetry + header + datalog from its
    // own session id. Events the screen itself reports — `use_command` — are
    // scoped per dispatch by `tui_command_meter`, which reads the session off
    // the screen's own seam and so follows `/new` and `/resume` on its own.
    if let Some(id) = &active_session_id {
        if let Ok(uuid) = uuid::Uuid::parse_str(id) {
            telemetry.set_session_id(uuid);
        }
    }
    let scope_ctx = CurrentContext {
        repo_origin: Some(repo),
        mode: Some(session_mode),
        ..CurrentContext::current()
    };

    let result = CurrentContext::scope(scope_ctx, || async {
        // Emit open_atomcode once at agent-flow entry. Meta-commands
        // (--version, --help, --update, login, logout, status, upgrade,
        // rollback, telemetry) return via handle_command before reaching
        // this point and must NOT emit open_atomcode.
        telemetry.track(Event::OpenAtomcode {
            dangerously_skip_permissions: cli.dangerously_skip_permissions,
        });

        // Language for the on-exit resume hint (mirrors the resolved UI locale).
        let hint_zh = cli
            .lang
            .as_deref()
            .map(|l| l.starts_with("zh"))
            .unwrap_or(matches!(
                config.language,
                Some(atomcode_config::locale::Locale::ZhCn)
            ));
        // Headless mode: -p / --prompt-file triggers non-interactive execution.
        let exit_code = if let Some(prompt) = effective_prompt {
            let verbose = cli.verbose || force_verbose;
            let capture = false;
            // Don't `?`-propagate here: an error must still fall through to the
            // telemetry.shutdown() below, otherwise this session's un-drained
            // mpsc events are lost. Capture the Result and let it bubble up only
            // *after* the flush. The run routes through the native runtime handle.
            let notifications_cfg = config.notifications.clone();
            let engine_runtime = native_headless_runtime
                .take()
                .expect("native headless runtime built above");
            let result = match run_native_headless(
                notifications_cfg,
                engine_runtime,
                UserInput {
                    text: prompt,
                    images,
                },
                runtime_cfg.provider_name.clone(),
                runtime_cfg.model.clone(),
                verbose,
                cli.output_format,
                capture,
                working_dir.clone(),
                cli.dangerously_skip_permissions,
                is_admin,
                false, // strict_unattended=false: preserve -p behaviour exactly
            )
            .await
            {
                Err(e) => Err(e),
                Ok((ec, _captured)) => Ok::<i32, anyhow::Error>(ec),
            };
            // Codex-style discovery hint on STDERR so the piped stdout stays the
            // clean assistant reply. Skipped for ephemeral runs (no session id).
            if let Some(id) = &active_session_id {
                eprintln!("\n{}", resume_hint_line(id, true, hint_zh));
            }
            result
        } else {
            // Fire-and-forget: spawn a setsid'd subprocess to stage the next
            // release if one is out. Detached so a Ctrl+C in this parent doesn't
            // also kill the download — that was the whole reason "exit and come
            // back" wasn't picking up v_next on short sessions. Only armed when
            // the user hasn't opted out via `auto_update = false` AND we're not
            // running as `atomcode.bak` (backup should stay pinned; see the
            // `is_running_as_backup` guard up top).
            if config.auto_update
                && !is_running_as_backup()
                && !cli.dev
                && !atomcode_config::config::offline::is_offline_active()
            {
                spawn_detached_upgrade_prep();
            }

            // Redirect fd 2 → $ATOMCODE_HOME/stderr.log before the TUI takes
            // ownership of the terminal. NSPasteboard deprecation warnings
            // (arboard clipboard polling, ~1.5 s interval) and any other
            // rogue C-lib stderr writes would otherwise land at the raw-mode
            // cursor position, painting into the input box.
            //
            // Only fires here — the TUI branch. Headless (-p/--prompt-file)
            // leaves stderr pointing at the real terminal so the user sees
            // actual errors in their shell/CI output.
            redirect_stderr_to_log_file();

            // The existing screen/host connection owns session switching;
            // no frontend-specific runtime wrapper is built here.
            let (runtime, coding_cfg) = native_tui_runtime
                .take()
                .expect("native TUI runtime built above");
            let front_end = tui_front_end.expect("interactive startup creates the frontend");
            {
                let screen = atomcode_tui::launch::Screen {
                    mascot: cli.mascot,
                    theme: screen_theme(cli.theme.as_deref(), config.ui.theme),
                    // The `[ui] mouse` default, with `--no-mouse` as the one-launch
                    // override — so `/config ui.mouse false` persists it and the flag
                    // still forces it off on a single run.
                    mouse: config.ui.mouse && !cli.no_mouse,
                    scrollbar: format!("{:?}", config.ui.scrollbar).to_lowercase(),
                    turn_rail: config.ui.turn_rail,
                    wrap_diff: config.ui.wrap_diff,
                    festive: cli.festive.clone(),
                    ..Default::default()
                };
                tracing::info!(
                    target: "atomcode::startup",
                    stage = "tui_enter",
                    total_ms = run_start.elapsed().as_millis() as u64,
                    "handing control to the row-assembled TUI"
                );
                // Handed to the adapter rather than stashed on the front end:
                // the front end was only carrying it for host control's benefit.
                let host_config: std::sync::Arc<dyn atomcode::host::HostConfig> =
                    std::sync::Arc::new(atomcode::tui_front::ConfigFile {
                        path: config_path.clone(),
                        working_dir: working_dir.clone(),
                        telemetry: Some(telemetry.clone()),
                        skip_permissions: cli.dangerously_skip_permissions,
                        provider_override: cli.provider.clone(),
                    });
                // `/bg` 要再起 runtime:和启动时同一条装配路径,配置按**那一刻**的
                // 文件读(期间 `/model`、`/config` 改过的都算),工作目录是前台那时
                // 所在的目录(`docs/plans/2026-09-25-bg-design.md` §二)。
                let spawn: atomcode::background::Spawn = {
                    let config_path = config_path.clone();
                    let telemetry = telemetry.clone();
                    let provider = cli.provider.clone();
                    let skip_permissions = cli.dangerously_skip_permissions;
                    let prompt_overrides = prompt_overrides.clone();
                    let review_home = review_home.clone();
                    std::sync::Arc::new(move |working_dir: std::path::PathBuf| {
                        let config_path = config_path.clone();
                        let telemetry = telemetry.clone();
                        let provider = provider.clone();
                        let review_home = review_home.clone();
                        let prompt_overrides = prompt_overrides.clone();
                        Box::pin(async move {
                            let config = if config_path.exists() {
                                atomcode_config::config::Config::load(&config_path)
                                    .map_err(|e| e.to_string())?
                            } else {
                                atomcode_config::config::Config::default()
                            };
                            let mut runtime_cfg = runtime_config_from(
                                &config,
                                &working_dir,
                                provider.as_deref(),
                                Some(telemetry),
                                skip_permissions,
                                true,
                            );
                            runtime_cfg.prompt_overrides = prompt_overrides;
                            runtime_cfg.next_prompt_suggestions = true;
                            // As for the first session: this one is on the screen,
                            // or a key away from it.
                            runtime_cfg.background_wakeups = true;
                            let front_end = atomcode_coding::front_end::FrontEnd::new();
                            let (runtime, config, _) = spawn_native_cli_runtime(
                                &runtime_cfg,
                                None,
                                interactive_provider_bootstrap(&runtime_cfg),
                                false,
                                tool_access,
                                true,
                                true,
                                Some(front_end.clone()),
                                Some(&review_home),
                            )
                            .await
                            .map_err(|e| e.to_string())?;
                            Ok(atomcode::background::Spawned {
                                runtime,
                                front_end,
                                config,
                            })
                        })
                            as futures::future::BoxFuture<
                                'static,
                                Result<atomcode::background::Spawned, String>,
                            >
                    })
                };
                let result = atomcode::tui_front::run(
                    runtime,
                    front_end,
                    coding_cfg,
                    Some(host_config),
                    &screen,
                    config_path.clone(),
                    Some(telemetry.clone()),
                    startup_notice,
                    whats_new,
                    Some(spawn),
                    Some(review_home.clone()),
                    process_start,
                )
                .await
                .map_err(|why| anyhow::anyhow!(why));
                // 退出时在前台的那个会话一句(换过前台就不是启动时那个;空会话
                // 不打),再加上退出时停掉的每个后台会话一句——同一个格式。宿主
                // 说不出的时候(没起到屏幕)才退回启动时那个。
                let (foreground, background) = match &result {
                    Ok(Some(left)) => (left.foreground.clone(), left.background.clone()),
                    _ => (active_session_id.clone(), Vec::new()),
                };
                let _ = print_exit_resume_hints(&atomcode::exit_resume_hints(
                    BIN_NAME,
                    foreground.as_deref(),
                    &background,
                    hint_zh,
                ));
                let result = result.map(|_| 0);
                // The same flush every other exit path gets below.
                telemetry
                    .shutdown(std::time::Duration::from_millis(500))
                    .await;
                // `/upgrade` (or `/upgrade rollback`) replaced the binary and
                // closed the screen: start the new one now that the terminal is
                // back, the way the classic screen does.
                if let Some(restart) = atomcode::tui_upgrade::take_restart() {
                    if restart.rolled_back {
                        // The OLDER build takes over, bare, in this directory:
                        // it may not know this launch's flags, nor open the
                        // session this build wrote. What the rollback did is
                        // said here — the older build knows nothing of it — and
                        // nothing may tell it it was "upgraded".
                        for note in &restart.notes {
                            println!("{note}");
                        }
                        std::env::remove_var(UPGRADED_FROM_ENV);
                        // Returns only when the start failed.
                        #[cfg(unix)]
                        atomcode_capabilities::tools::bash::kill_running_commands();
                        let Err(error) = atomcode_updater::restart_fresh(&restart.exe);
                        eprintln!(
                            "{}",
                            t(Msg::CliRolledBackPreviousVersionStartedRun {
                                error: &format!("{:#}", error)
                            })
                        );
                    } else {
                        // The version we leave rides along so the new process
                        // can say it was upgraded.
                        std::env::set_var(
                            UPGRADED_FROM_ENV,
                            format!("v{}", env!("CARGO_PKG_VERSION")),
                        );
                        // Returns only when the start failed.
                        #[cfg(unix)]
                        atomcode_capabilities::tools::bash::kill_running_commands();
                        let Err(e) = atomcode_updater::re_exec_self(Some(&restart.exe));
                        eprintln!(
                            "{}",
                            t(Msg::CliUpgradeAppliedReExecFailedNew {
                                error: &e.to_string()
                            })
                        );
                        std::env::remove_var(UPGRADED_FROM_ENV);
                    }
                }
                return result;
            }
        };

        // Flush telemetry on EVERY exit path — Ok and Err alike. Both session
        // arms above return their Result into `exit_code` instead of using `?`,
        // so an errored TUI/headless run still drains the in-memory mpsc queue
        // here before the error bubbles up to async_main's exit(1). Without this
        // the tail of any session that ended in an error was silently dropped.
        telemetry
            .shutdown(std::time::Duration::from_millis(500))
            .await;
        exit_code
    })
    .await;

    result
}

/// On macOS the NSPasteboard runtime prints deprecation warnings to
/// stderr when arboard calls into AppKit (via clipboard polling for
/// the "ctrl+v to paste image" hint). In raw mode, stderr shares the
/// TTY with the TUI paint stream, so those warnings paint into the
/// input box at whatever cursor row happens to be active. Other libs
/// (LSP, MCP shells) can leak the same way.
///
/// Redirect fd 2 to `$ATOMCODE_HOME/stderr.log` once we know we're
/// entering interactive TUI mode. plain / headless / piped paths
/// don't call this — they want stderr to reach the terminal so the
/// user sees real errors.
///
/// Best-effort: if the home dir can't be created or the file can't
/// be opened, do nothing and let stderr leak (the original bug); we
/// don't want to take down atomcode startup because logging failed.
#[cfg(unix)]
fn redirect_stderr_to_log_file() {
    use std::os::unix::io::AsRawFd;
    // Both halves come from `distribution`, which is what `HOME_ENV`'s doc
    // comment asks of the resolvers it enumerates — this is one of them. The
    // fallback is rarely taken (`bootstrap_home` has normally set the variable
    // already), and that is exactly why a literal here is a liability: the one
    // path that reaches it is the one nobody exercises.
    let home_env = std::env::var_os(atomcode_config::distribution::HOME_ENV);
    let Some(home) = home_env
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(atomcode_config::distribution::HOME_DIR_NAME)))
    else {
        return;
    };
    if std::fs::create_dir_all(&home).is_err() {
        return;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("stderr.log"))
    else {
        return;
    };
    // Write a session marker so users can see in stderr.log where
    // each atomcode session starts — helps separate one run's noise
    // from another's when grepping for actual problems.
    // Use epoch seconds (std::time only — no chrono dep needed).
    let epoch_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let marker = format!("\n--- atomcode session start (unix={epoch_secs}) ---\n");
    let _ = std::io::Write::write_all(&mut std::io::BufWriter::new(&file), marker.as_bytes());
    // SAFETY: dup2 swaps the file descriptor table entry for fd 2
    // to point at `file`'s underlying fd. This is a standard, safe
    // operation; the worst case (dup2 fails) is the redirect doesn't
    // happen and we log nothing — same as the no-redirect baseline.
    unsafe {
        libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO);
    }
    // Intentionally keep `file` alive via the dup2 — the kernel
    // holds a reference to the underlying inode, so even after
    // `file` is dropped, fd 2 stays pointing at the same file.
    // No need to std::mem::forget.
}

#[cfg(not(unix))]
fn redirect_stderr_to_log_file() {
    // Windows: NSPasteboard is mac-only; arboard on Windows uses
    // OpenClipboard which doesn't NSLog. Not a known leak path.
    // No-op for now; revisit if a similar Windows issue surfaces.
}

/// The persistent tracing log path: `<config_dir>/logs/atomcode.log`. Pure so the
/// join rule is unit-testable; the config dir is resolved by `Config::config_dir()`
/// (which is `ATOMCODE_HOME`- AND sudo-aware via `real_home_dir`), so the log lands
/// next to config/sessions instead of diverging under `sudo` — plain `dirs::home_dir()`
/// there points at root's home, where the user would never find the log.
fn atomcode_log_path(config_dir: std::path::PathBuf) -> std::path::PathBuf {
    config_dir.join("logs").join("atomcode.log")
}

/// The default `RUST_LOG` directive when the env var is unset: `info` for everything,
/// with the chatty transport crates pinned to `warn` so the log stays about atomcode.
const DEFAULT_LOG_DIRECTIVES: &str =
    "info,hyper=warn,hyper_util=warn,h2=warn,rustls=warn,reqwest=warn,tower=warn,mio=warn";

/// Install a global tracing subscriber that writes to `<config_dir>/logs/atomcode.log`.
///
/// The whole workspace emits `tracing::` diagnostics but historically installed NO
/// subscriber, so every line (including the `atomcode-label:` middleware trace) went
/// to the no-op dispatcher and vanished. This wires them to a file.
///
/// Keep diagnostics off stderr. The TUI redirects it to a file that can be on
/// the same full disk as the log, so even reporting a failed write can panic.
///
/// Fail-open: any error (can't create dir/file, subscriber already set) leaves the
/// process running with logging simply disabled. Called once, early.
fn init_file_logging() {
    use std::io::Write as _;
    let path = atomcode_log_path(Config::config_dir());
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let Ok(mut log) = file_log::RotatingLog::open(path) else {
        return;
    };
    // Session marker so users can tell one run's lines from another's when grepping.
    let epoch_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let marker = format!("--- atomcode session start (unix={epoch_secs}) ---\n");
    let _ = log.write_all(marker.as_bytes());

    let filter = std::env::var("RUST_LOG")
        .ok()
        .and_then(|v| tracing_subscriber::EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_DIRECTIVES));

    // A `Mutex` over a writer is tracing-subscriber's OWN built-in `MakeWriter`: its
    // `MutexGuardWriter` holds the lock for the WHOLE formatted event, so concurrent
    // traces from tokio workers can't interleave mid-line (a per-`write()` re-lock
    // would).
    let _ = tracing_subscriber::fmt()
        .log_internal_errors(false)
        .with_ansi(false) // file, not a terminal
        .with_env_filter(filter)
        .with_writer(std::sync::Mutex::new(log))
        .try_init(); // Err only if a subscriber is already set — fine, ignore.
}

/// `resume <id> -p "…"` is the headless form the `--help` text promises
/// ("Mirrors `--resume`"). The `resume` subcommand is not a terminal command —
/// it falls through to the normal launch — so its headless input has to reach
/// the same top-level field `--resume` reads. Folding it here keeps one launch
/// path and one source of truth for "is this headless".
fn fold_resume_headless(cli: &mut Cli) -> anyhow::Result<()> {
    let Some(Commands::Resume {
        prompt,
        prompt_file,
        ..
    }) = &mut cli.command
    else {
        return Ok(());
    };
    let prompt = prompt.take();
    let prompt_file = prompt_file.take();
    if prompt.is_none() && prompt_file.is_none() {
        return Ok(());
    }
    // `atomcode -p a resume <id> -p b` names two different prompts for one
    // launch; refuse instead of silently picking one.
    if cli.prompt.is_some() || cli.prompt_file.is_some() {
        anyhow::bail!(t(Msg::CliHeadlessPromptGivenTwicePassP));
    }
    cli.prompt = prompt;
    cli.prompt_file = prompt_file;
    Ok(())
}

fn resolve_prompt_overrides(cli: &Cli) -> anyhow::Result<atomcode_coding::host::PromptOverrides> {
    fn read(
        text: &Option<String>,
        file: &Option<std::path::PathBuf>,
    ) -> anyhow::Result<Option<String>> {
        let value = match (text, file) {
            (Some(text), _) => Some(text.clone()),
            (_, Some(path)) => Some(std::fs::read_to_string(path).map_err(|e| {
                anyhow::anyhow!(t(Msg::CliReadSystemPromptFile {
                    path: &path.display().to_string(),
                    error: &e.to_string()
                }))
            })?),
            _ => None,
        };
        if value.as_ref().is_some_and(|text| text.trim().is_empty()) {
            anyhow::bail!(t(Msg::CliSystemPromptOverridesNotEmpty));
        }
        Ok(value)
    }
    Ok(atomcode_coding::host::PromptOverrides {
        replace: read(&cli.system_prompt, &cli.system_prompt_file)?,
        append: read(&cli.append_system_prompt, &cli.append_system_prompt_file)?,
    })
}

/// Apply launch-time provider/model overrides to the process-owned config.
///
/// The runtime already resolves `--provider` directly, but TUI respawns and live views
/// read `config.default_provider`. Keeping those two sources different makes the footer
/// correct while synchronized WebUI tabs expose and reload the wrong provider. This is
/// deliberately in-memory only; persistence remains owned by `/model` and WebUI settings.
fn apply_cli_runtime_overrides(
    config: &mut atomcode_config::config::Config,
    provider_override: Option<&str>,
    model_override: Option<&str>,
) -> anyhow::Result<()> {
    // A qualified `provider/model` that is itself a configured selection is a
    // complete route, not a model name to send to whichever account happens to
    // be active. Keep `--provider` authoritative when both flags are supplied;
    // in that case `--model` retains its historical meaning as an override of
    // the explicitly selected provider's model.
    if let Some(selection) = model_override.filter(|selection| {
        provider_override.is_none() && selection.contains('/') && config.selection_exists(selection)
    }) {
        let selection = selection.to_string();
        config.default_model = Some(selection.clone());
        config.default_provider = selection;
        return Ok(());
    }
    // A qualified model whose prefix names another configured account is
    // almost certainly a provider-selection typo. Fail before making a request
    // to the currently active account with the other account's model id.
    if provider_override.is_none() {
        if let Some(model) = model_override {
            if let Some((account, _)) = model.split_once('/') {
                if config.logical_accounts().contains_key(account)
                    && config
                        .resolve_model(None)
                        .is_ok_and(|active| active.account_id != account)
                {
                    anyhow::bail!(t(Msg::CliModelBelongsAccountWhileActiveModel {
                        model: &model.to_string(),
                        account: &account.to_string()
                    }));
                }
            }
        }
    }
    let provider_name = provider_override
        .map(str::to_string)
        // Fall back to the canonical active selection (new-schema `default_model`
        // then legacy `default_provider`), not `default_provider` alone.
        .or_else(|| config.effective_model_selection())
        .unwrap_or_default();
    // Route the optional `--model` override to whichever schema holds the
    // selection (legacy `[providers.*]` or new-schema `[models.*]`); bail if the
    // selection is unknown so `--provider bogus` is a no-op as before.
    if let Some(model) = model_override {
        if let Some(p) = config.providers.get_mut(&provider_name) {
            p.model = model.to_string();
        } else if let Some(m) = config.models.get_mut(&provider_name) {
            m.model = model.to_string();
        } else {
            return Ok(());
        }
    } else if !config.selection_exists(&provider_name) {
        return Ok(());
    }
    if provider_override.is_some() {
        // `default_model` is canonical (`effective_model_selection` prefers it);
        // sync the legacy field too so a new-schema override takes effect.
        config.default_model = Some(provider_name.clone());
        config.default_provider = provider_name;
    }
    Ok(())
}

/// Derive the coding runtime config from the current config + working dir.
/// Shared by the initial runtime and the in-TUI runtime-spawn override so
/// both resolve the provider identically.
///
/// `provider_override` is the `--provider` flag: it must flow through the SAME
/// `active_provider` resolution (honor the override, fall back when the default
/// points to a deleted section). Reading `default_provider` directly silently
/// ignored `--provider`, so a headless `--provider X` run picked the config
/// default instead of X.
pub(crate) fn runtime_config_from(
    config: &atomcode_config::config::Config,
    working_dir: &std::path::Path,
    provider_override: Option<&str>,
    telemetry: Option<std::sync::Arc<atomcode_telemetry::Telemetry>>,
    dangerously_skip_permissions: bool,
    interactive: bool,
) -> atomcode_coding::CodingRuntimeConfig {
    let mut runtime = atomcode_coding::CodingRuntimeConfig::from_config(
        config,
        working_dir,
        atomcode_coding::config::product_dirs_from_env(),
        provider_override,
        telemetry,
        dangerously_skip_permissions,
        interactive,
    );
    // The process locale has already resolved CLI `--lang` > config > env.
    runtime.preferred_language = Some(atomcode_config::i18n::current_locale());
    runtime
}

/// Configure an ACP session and its model selector from the same configuration read.
fn acp_session_settings(
    config: Config,
    cwd: &std::path::Path,
    provider: Option<&str>,
    auto_approve: bool,
) -> (
    atomcode::acp::engine::EngineConfig,
    Vec<agent_client_protocol::schema::v1::SessionConfigOption>,
) {
    let runtime_cfg = runtime_config_from(&config, cwd, provider, None, auto_approve, true);
    use agent_client_protocol::schema::v1::{
        SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
    };
    let session_config_options = {
        let mut options: Vec<SessionConfigOption> = Vec::new();
        // Execution mode: always available, same ids/names as the
        // `modes` advertised in the session setup response.
        let modes = atomcode::acp::options::session_modes();
        options.push(
            SessionConfigOption::select(
                atomcode::acp::options::MODE_CONFIG_ID,
                "Mode",
                runtime_cfg.initial_mode.wire(),
                modes
                    .iter()
                    .map(|m| {
                        SessionConfigSelectOption::new(m.id.0.as_ref().to_string(), m.name.clone())
                    })
                    .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::Mode),
        );
        // Reasoning effort: always available; the active provider
        // adapter decides whether the tier has an effect.
        let current_effort = config
            .effective_model_selection()
            .and_then(|sel| config.provider_config_for_selection(&sel))
            .and_then(|provider| provider.reasoning_effort.clone())
            .unwrap_or_else(|| "off".to_string());
        options.push(
            SessionConfigOption::select(
                atomcode::acp::options::REASONING_EFFORT_CONFIG_ID,
                t(Msg::AcpEffort),
                current_effort,
                atomcode::acp::options::REASONING_EFFORT_TIERS
                    .into_iter()
                    .map(|(value, name)| SessionConfigSelectOption::new(value.to_string(), t(name)))
                    .collect::<Vec<_>>(),
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        );
        // Model selector: only when a model catalog is configured.
        let mut ids: Vec<String> = config.logical_models().keys().cloned().collect();
        ids.sort();
        if !ids.is_empty() {
            let current = config
                .effective_model_selection()
                .filter(|id| ids.contains(id))
                .unwrap_or_else(|| ids[0].clone());
            options.push(
                SessionConfigOption::select(
                    atomcode::acp::options::MODEL_CONFIG_ID,
                    "Model",
                    current,
                    ids.into_iter()
                        .map(|id| SessionConfigSelectOption::new(id.clone(), id))
                        .collect::<Vec<_>>(),
                )
                .category(SessionConfigOptionCategory::Model),
            );
        }
        options
    };
    let cwd = cwd.to_owned();
    let resolve: Arc<atomcode::acp::SessionModelResolver> = Arc::new(move |model| {
        config.resolve_model(Some(model)).ok()?;
        let runtime = runtime_config_from(&config, &cwd, Some(model), None, auto_approve, true);
        (!runtime.model.is_empty()).then(|| runtime.agent_config())
    });
    let engine =
        atomcode::acp::engine::EngineConfig::from_coding_config(runtime_cfg.agent_config())
            .with_model_resolver(Some(resolve))
            .with_host_parts(move |cwd| acp_host_parts(&runtime_cfg, cwd));
    (engine, session_config_options)
}

/// What an ACP session is started with besides its model: the same plugins,
/// external agents, quota source and picture reading as a session in the terminal.
fn acp_host_parts(
    cfg: &atomcode_coding::CodingRuntimeConfig,
    cwd: &std::path::Path,
) -> atomcode::acp::engine::HostParts {
    let mut prepare = atomcode_coding::prepare_from_config(cfg);
    prepare.plugin_skill_dirs = atomcode_daemon::gather_plugin_skill_dirs_for(cwd);
    prepare.rate_limit_source = Some(atomcode_daemon::coding_plan_rate_limit_source());
    atomcode::acp::engine::HostParts {
        prepare,
        plugin_hooks: atomcode_daemon::installed_plugin_hook_source(),
        image_preprocessor: Some(Arc::new(crate::vision::VlImagePreprocessor::new(
            atomcode_daemon::coding_provider_factory(),
            cfg.agent_config(),
        ))),
    }
}

/// Select the interactive startup mode through the same unified provider/model
/// resolution result that will be assembled by the runtime.
///
/// Inspecting the raw config here would either see only the legacy schema or
/// repeat resolution with subtly different fallback behavior. `runtime_cfg`
/// already owns the exact resolved provider/model for this spawn.
fn interactive_provider_bootstrap(
    runtime_cfg: &atomcode_coding::CodingRuntimeConfig,
) -> atomcode_coding::ProviderBootstrap {
    if !runtime_cfg.model.is_empty() {
        atomcode_coding::ProviderBootstrap::RecoverAuthentication
    } else {
        atomcode_coding::ProviderBootstrap::Unavailable(
            atomcode_coding::ProviderUnavailableReason::NotConfigured,
        )
    }
}

/// The tools a run offers the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolAccess {
    All,
    ReadOnly,
    None,
}

impl ToolAccess {
    fn from_flags(no_tools: bool, read_only: bool) -> Self {
        match (no_tools, read_only) {
            (true, _) => Self::None,
            (false, true) => Self::ReadOnly,
            (false, false) => Self::All,
        }
    }
}

pub(crate) async fn spawn_native_cli_runtime(
    cfg: &atomcode_coding::CodingRuntimeConfig,
    resume_session_id: Option<String>,
    bootstrap: atomcode_coding::ProviderBootstrap,
    ephemeral: bool,
    tool_access: ToolAccess,
    fork_on_session_in_use: bool,
    // TUI-only opt-in: turn a `max_rounds` hit into the interactive
    // continue/stop checkpoint. The checkpoint render arm lives in the TUI
    // event loop, so headless (`-p`) callers pass `false` — otherwise the
    // kernel would emit a checkpoint Request with no requester and fail-closed.
    round_cap_checkpoint: bool,
    // A front end outside the runtime's App (`atomcode --tui`), fed from every
    // App the runtime builds. `None` when the driver reads the runtime's events.
    front_end: Option<Arc<atomcode_coding::front_end::FrontEnd>>,
    // Where `code_review` may run out of view: the terminal's background
    // sessions, bound once the screen is up. Only a runtime with a front end of
    // its own can be told apart as "the one in front", so the port is built
    // only for those; every other driver reviews inline.
    review_home: Option<&atomcode::background::ReviewHome>,
) -> anyhow::Result<(
    atomcode_coding::CodingRuntime,
    atomcode_coding::CodingAgentConfig,
    Option<ContinuedCliSession>,
)> {
    let mut agent = atomcode::automation_agent_config(cfg);
    agent.round_cap_checkpoint = round_cap_checkpoint;
    let (session, imported_lease, continued_session) = if ephemeral {
        (atomcode_coding::SessionMode::Disabled, None, None)
    } else {
        match resume_session_id {
            Some(id) => {
                let manager = atomcode_capabilities::session::SessionManager::for_project(
                    &agent.working_dir,
                    &atomcode_coding::config::product_dirs_from_env(),
                );
                match manager.acquire_lease(&id) {
                    Ok(lease) => {
                        atomcode_daemon::legacy_convert::ensure_native(&manager, &lease)?;
                        (
                            atomcode_coding::SessionMode::Resume(id.clone()),
                            Some(lease),
                            Some(ContinuedCliSession {
                                id,
                                forked_from: None,
                            }),
                        )
                    }
                    Err(error) if should_fork_busy_continue(fork_on_session_in_use, &error) => {
                        let fork_id = uuid::Uuid::new_v4().to_string();
                        let (forked, lease) = manager.fork_native_session(
                            &id,
                            &fork_id,
                            atomcode_capabilities::session::now_ms(),
                        )?;
                        (
                            atomcode_coding::SessionMode::Resume(forked.meta.id.clone()),
                            Some(lease),
                            Some(ContinuedCliSession {
                                id: forked.meta.id,
                                forked_from: Some(id),
                            }),
                        )
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            None => (atomcode_coding::SessionMode::Fresh, None, None),
        }
    };
    // Build the driver-neutral half from the runtime config (external-agent
    // subagents, MCP, full-capability defaults), then overlay what makes THIS
    // driver different. `ToolAccess::None` closes the entire model tool catalog; the
    // CLI serves both interactive and headless spawns, which is why
    // `prepare_from_config` resolves bypass-downgrade from `cfg.interactive`.
    let mut prepare = atomcode_coding::prepare_from_config(cfg);
    if ephemeral {
        // This headless session is neither shown in a picker nor persisted.
        // Its first prompt must not spend a separate model call on a title.
        prepare.host_plugins = prepare.host_plugins.with_layer(
            atomcode_coding::host::Layer::new().disable("session-title-on-first-prompt"),
        );
    }
    if tool_access == ToolAccess::None {
        prepare.tools = false;
        prepare.skill_dirs = Some(Vec::new());
        prepare.plugin_skill_dirs = Vec::new();
        prepare.mcp = false;
        prepare.external_subagents = Vec::new();
        prepare.memory = false;
        prepare.web = false;
        prepare.review = false;
        prepare.request_user_input = false;
    } else {
        prepare.plugin_skill_dirs = atomcode_daemon::gather_plugin_skill_dirs_for(&cfg.working_dir);
    }
    // `-p` and a scheduled task answer every question with "no answer": a tool
    // that can only cost a round. The prompt says to decide instead.
    if front_end.is_none() {
        prepare.request_user_input = false;
    }
    prepare.subagents = atomcode_coding::SubagentPolicy::Enabled;
    if tool_access == ToolAccess::ReadOnly {
        prepare = prepare.into_read_only();
    }
    prepare.session = session;
    prepare.rate_limit_source = Some(atomcode_daemon::coding_plan_rate_limit_source());
    prepare.review_delegate = match (review_home, &front_end) {
        (Some(home), Some(front_end)) => Some(home.delegate_for(front_end)),
        _ => None,
    };
    // The screen is the driver that asks whether to trust a project, and the
    // only one here with a front end.
    prepare.restrict_undecided_projects = front_end.is_some();
    prepare.front_end = front_end;
    let start = atomcode_coding::CodingRuntimeStart {
        agent: agent.clone(),
        prepare,
        provider_factory: atomcode_daemon::coding_provider_factory(),
        plugin_hooks: atomcode_daemon::installed_plugin_hook_source(),
        // Restore the TUI's VL image recognition (dropped when the legacy
        // bridge was retired): convert images to text for non-vision models
        // inside the async turn, so it never blocks the UI. See `vision`.
        image_preprocessor: Some(std::sync::Arc::new(
            crate::vision::VlImagePreprocessor::new(
                atomcode_daemon::coding_provider_factory(),
                agent.clone(),
            ),
        )),
    };
    let runtime = match imported_lease {
        Some(lease) => {
            atomcode_coding::CodingRuntime::start_with_session_lease(start, bootstrap, lease).await
        }
        None => atomcode_coding::CodingRuntime::start_with_bootstrap(start, bootstrap).await,
    }
    .map_err(anyhow::Error::new)?;
    Ok((runtime, agent, continued_session))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContinuedCliSession {
    id: String,
    forked_from: Option<String>,
}

fn should_fork_busy_continue(
    fork_on_session_in_use: bool,
    error: &atomcode_capabilities::session::SessionStoreError,
) -> bool {
    fork_on_session_in_use
        && matches!(
            error,
            atomcode_capabilities::session::SessionStoreError::SessionInUse { .. }
        )
}

/// Decide whether to auto-approve a headless approval request.
///
/// A request only reaches this point when a gate (BashWorkspaceGate /
/// ApprovalMiddleware) already escalated the tool call — i.e. it is NOT
/// trivially safe.  `-p` approves an escalated shell command (`bash` / `bash_start`);
/// skip_permissions blanket-approves everything; scheduled
/// runs (strict_unattended=true) refuse everything because no human is present
/// to vet a destructive or out-of-workspace command.
pub(crate) fn headless_auto_approve(
    strict_unattended: bool,
    skip_permissions: bool,
    tool: &str,
) -> bool {
    if strict_unattended {
        return false; // scheduled: deny everything that was escalated to approval
    }
    // -p approves an escalated shell command — backgrounded through `bash_start` as
    // much as run through `bash`, since it is the same command.
    skip_permissions || matches!(tool, "bash" | "bash_start")
}

fn write_headless_json_event(event: &headless_json::HeadlessEvent) -> io::Result<()> {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    output.write_all(&headless_json::line(event)?)?;
    output.flush()
}

pub(crate) async fn run_native_headless(
    notifications_cfg: atomcode_config::config::NotificationConfig,
    runtime: atomcode_coding::CodingRuntime,
    input: UserInput,
    provider_name: String,
    model_name: String,
    verbose: bool,
    output_format: HeadlessOutputFormat,
    capture: bool,
    working_dir: PathBuf,
    skip_permissions: bool,
    is_admin: bool,
    strict_unattended: bool,
) -> Result<(i32, Option<String>)> {
    let (code, text, _diagnostic) = run_native_headless_detailed(
        notifications_cfg,
        runtime,
        (input, None),
        provider_name,
        model_name,
        verbose,
        output_format,
        capture,
        working_dir,
        skip_permissions,
        is_admin,
        strict_unattended,
    )
    .await?;
    Ok((code, text))
}

pub(crate) async fn run_native_headless_detailed(
    notifications_cfg: atomcode_config::config::NotificationConfig,
    runtime: atomcode_coding::CodingRuntime,
    (input, context): (UserInput, Option<String>),
    provider_name: String,
    model_name: String,
    verbose: bool,
    output_format: HeadlessOutputFormat,
    capture: bool,
    working_dir: PathBuf,
    skip_permissions: bool,
    is_admin: bool,
    strict_unattended: bool,
) -> Result<(i32, Option<String>, Option<String>)> {
    use atomcode_capabilities::tools::{ApprovalRequest, ApprovalResponse, APPROVAL_KIND};
    use atomcode_coding::{CodingRuntimeEvent, TurnCompletion};
    use atomcode_kernel::event::{AgentEvent as KernelEvent, StopReason};

    HEADLESS_MODE.store(true, Ordering::Relaxed);
    if skip_permissions {
        eprintln!(
            "{}",
            atomcode_config::i18n::t(atomcode_config::i18n::Msg::BypassWarningHeadless)
        );
    }
    if is_admin {
        eprintln!(
            "{}",
            atomcode_config::i18n::t(atomcode_config::i18n::Msg::AdminWarningHeadless)
        );
    }

    let atomcode_coding::CodingRuntime {
        handle,
        mut events,
        task,
        session,
    } = runtime;
    let jsonl = output_format == HeadlessOutputFormat::Jsonl;
    let captured = capture.then(String::new);
    let mut failure_diagnostic: Option<String> = None;
    if jsonl {
        write_headless_json_event(&headless_json::HeadlessEvent::RunStarted {
            schema_version: 1,
            session_id: session.map(|binding| binding.id),
            provider: provider_name,
            model: model_name,
        })?;
    }
    if let Err(error) = handle
        .wait_mcp_ready(atomcode_capabilities::mcp::CONNECT_TIMEOUT)
        .await
    {
        if jsonl {
            let message = error.to_string();
            write_headless_json_event(&headless_json::HeadlessEvent::Error {
                message: message.clone(),
                http_status: None,
                code: Some("mcp_not_ready".into()),
                retryable: None,
            })?;
            write_headless_json_event(&headless_json::HeadlessEvent::RunFailed {
                exit_code: 1,
                message,
            })?;
            let _ = handle.shutdown().await;
            let _ = task.await;
            return Ok((1, captured, Some(error.to_string())));
        }
        let _ = handle.shutdown().await;
        let _ = task.await;
        return Err(anyhow::Error::new(error));
    }
    let started = std::time::Instant::now();
    if let Err(error) = handle.submit_with_context(input, context).await {
        if jsonl {
            let message = error.to_string();
            write_headless_json_event(&headless_json::HeadlessEvent::Error {
                message: message.clone(),
                http_status: None,
                code: Some("submit_failed".into()),
                retryable: None,
            })?;
            write_headless_json_event(&headless_json::HeadlessEvent::RunFailed {
                exit_code: 1,
                message,
            })?;
            let _ = handle.shutdown().await;
            let _ = task.await;
            return Ok((1, captured, Some(error.to_string())));
        }
        let _ = handle.shutdown().await;
        let _ = task.await;
        return Err(anyhow::Error::new(error));
    }
    let mut captured = captured;
    let mut last_text_ended_with_newline = true;
    let mut tool_calls = 0usize;
    let mut total_tokens = 0usize;
    let mut prompt_tokens = 0usize;
    let mut completion_tokens = 0usize;
    let mut cached_tokens = 0usize;
    let mut rounds = 0usize;
    let mut ttft_ms: Option<u64> = None;
    let mut had_denial = false;
    let mut exit_code = 0;
    let mut saw_turn_terminal = false;
    let mut thinking_line_open = false;

    fn close_native_thinking(open: &mut bool) {
        let mut output = String::new();
        close_thinking_chunk(&mut output, open);
        if !output.is_empty() {
            eprint!("{output}");
            let _ = io::stderr().flush();
        }
    }

    while let Some(envelope) = events.recv().await {
        match envelope.event {
            CodingRuntimeEvent::Agent(KernelEvent::TextDelta(text)) => {
                ttft_ms.get_or_insert_with(|| started.elapsed().as_millis() as u64);
                close_native_thinking(&mut thinking_line_open);
                if !text.is_empty() {
                    last_text_ended_with_newline = text.ends_with('\n');
                }
                if let Some(buffer) = captured.as_mut() {
                    buffer.push_str(&text);
                }
                if jsonl {
                    write_headless_json_event(&headless_json::HeadlessEvent::MessageDelta {
                        text,
                    })?;
                } else {
                    print!("{text}");
                    io::stdout().flush()?;
                }
            }
            CodingRuntimeEvent::Agent(KernelEvent::Reasoning(text)) => {
                ttft_ms.get_or_insert_with(|| started.elapsed().as_millis() as u64);
                if jsonl {
                    write_headless_json_event(&headless_json::HeadlessEvent::ReasoningDelta {
                        text,
                    })?;
                } else if verbose {
                    let mut output = String::new();
                    format_thinking_chunk(&mut output, &mut thinking_line_open, &text);
                    eprint!("{output}");
                    let _ = io::stderr().flush();
                }
            }
            CodingRuntimeEvent::Agent(KernelEvent::ToolStarted { call }) => {
                ttft_ms.get_or_insert_with(|| started.elapsed().as_millis() as u64);
                close_native_thinking(&mut thinking_line_open);
                tool_calls += 1;
                if jsonl {
                    write_headless_json_event(&headless_json::HeadlessEvent::ToolStarted {
                        id: call.id,
                        name: call.name,
                        arguments: call.arguments,
                    })?;
                } else if verbose {
                    eprintln!(
                        "[tool→ {}] {}",
                        call.name,
                        truncate_log_line(&call.arguments, 120)
                    );
                }
            }
            // Model-visible context the person did not type — a delegated
            // agent's report, a continuation the engine asked for. Shown under
            // `-v` for the same reason the TUI draws it: without it the model
            // and the person are reading two different conversations.
            //
            // Deliberately NOT added to the JSONL schema here. That stream is a
            // versioned contract read by other programs, and this session has
            // already paid for the lesson that a `serde(tag=…)` reader fails
            // the whole file on a kind it does not know (`SESSION_FORMAT_VERSION`
            // 1 → 2). Putting it there is a schema decision with a version bump,
            // not a line added in passing.
            CodingRuntimeEvent::Agent(KernelEvent::ContextAdded { text, source }) => {
                if !jsonl && verbose {
                    close_native_thinking(&mut thinking_line_open);
                    eprintln!("[context {source:?}] {}", truncate_log_line(&text, 200));
                }
            }
            CodingRuntimeEvent::Agent(KernelEvent::ToolResult { result }) => {
                close_native_thinking(&mut thinking_line_open);
                if jsonl {
                    write_headless_json_event(&headless_json::HeadlessEvent::ToolCompleted {
                        id: result.call_id,
                        content: result.content,
                        is_error: result.is_error,
                    })?;
                } else if verbose {
                    eprintln!(
                        "[tool← {}] {} chars",
                        if result.is_error { "error" } else { "ok" },
                        format_verbose_tool_chunk(&result.content).chars().count()
                    );
                }
            }
            CodingRuntimeEvent::Agent(KernelEvent::Usage(meta)) => {
                rounds += 1;
                total_tokens = total_tokens
                    .saturating_add((meta.tokens.prompt + meta.tokens.completion) as usize);
                prompt_tokens = prompt_tokens.saturating_add(meta.tokens.prompt as usize);
                completion_tokens =
                    completion_tokens.saturating_add(meta.tokens.completion as usize);
                cached_tokens = cached_tokens.saturating_add(meta.tokens.cached as usize);
                if jsonl {
                    write_headless_json_event(&headless_json::HeadlessEvent::Usage {
                        round: meta.round,
                        turn_id: meta.turn_id,
                        request_id: meta.request_id,
                        prompt_tokens: meta.tokens.prompt,
                        completion_tokens: meta.tokens.completion,
                        cached_tokens: meta.tokens.cached,
                        elapsed_ms: meta.elapsed_ms,
                        reasoning_elapsed_ms: meta.reasoning_elapsed_ms,
                    })?;
                } else if verbose {
                    eprintln!(
                        "[tokens] prompt={} completion={} cached={}",
                        meta.tokens.prompt, meta.tokens.completion, meta.tokens.cached
                    );
                }
            }
            CodingRuntimeEvent::Agent(KernelEvent::Error {
                message,
                http_status,
                code,
                retryable,
                // 这道标记与 headless 的输出无关(它要的是原因本身),模式吃掉即可。
                ends_turn: _,
                retry_after_secs: _,
            }) => {
                close_native_thinking(&mut thinking_line_open);
                failure_diagnostic = Some(message.chars().take(8192).collect());
                if jsonl {
                    write_headless_json_event(&headless_json::HeadlessEvent::Error {
                        message,
                        http_status,
                        code,
                        retryable,
                    })?;
                } else if retryable.is_some() {
                    eprintln!(
                        "[error] {}",
                        atomcode_i18n::provider_error::advice_with_original(&message)
                    );
                } else {
                    eprintln!("[error] {message}");
                }
                exit_code = 1;
            }
            CodingRuntimeEvent::Agent(KernelEvent::StreamRecovery {
                attempt,
                max_attempts,
                recovered,
            }) if jsonl => {
                write_headless_json_event(&headless_json::HeadlessEvent::Retry {
                    kind: "stream_recovery".into(),
                    attempt,
                    max_attempts,
                    recovered: Some(recovered),
                    backoff_secs: None,
                    reason: None,
                })?;
            }
            CodingRuntimeEvent::Agent(KernelEvent::OutputTruncationRecovery {
                attempt,
                max_attempts,
                reason,
            }) if jsonl => {
                write_headless_json_event(&headless_json::HeadlessEvent::Retry {
                    kind: "output_truncation".into(),
                    attempt,
                    max_attempts,
                    recovered: None,
                    backoff_secs: None,
                    reason,
                })?;
            }
            CodingRuntimeEvent::Agent(KernelEvent::ProviderRetry {
                attempt,
                max_attempts,
                backoff_secs,
                reason,
            }) => {
                if jsonl {
                    write_headless_json_event(&headless_json::HeadlessEvent::Retry {
                        kind: "provider_open".into(),
                        attempt,
                        max_attempts,
                        recovered: None,
                        backoff_secs: Some(backoff_secs),
                        reason: Some(reason),
                    })?;
                } else {
                    eprintln!(
                        "{}",
                        atomcode_config::i18n::t(atomcode_config::i18n::Msg::ApiErrorRetrying {
                            reason: &reason,
                            seconds: backoff_secs,
                            attempt,
                            max: max_attempts,
                        })
                    );
                }
            }
            CodingRuntimeEvent::Agent(
                KernelEvent::Warning(message) | KernelEvent::Hint(message),
            )
            | CodingRuntimeEvent::ControllerWarning(message)
            | CodingRuntimeEvent::PersistenceWarning(message)
            | CodingRuntimeEvent::GoalChanged(atomcode_coding::GoalProgress {
                phase: atomcode_coding::GoalPhase::Paused | atomcode_coding::GoalPhase::PausedAtCap,
                last_reason: Some(message),
                ..
            }) => {
                if jsonl {
                    write_headless_json_event(&headless_json::HeadlessEvent::Warning { message })?;
                } else {
                    eprintln!("[warning] {message}")
                }
            }
            CodingRuntimeEvent::Agent(KernelEvent::RateLimited {
                reset_at_display,
                reset_label,
                secs_until_reset,
                auto_resuming,
                server_message,
            }) => {
                if jsonl {
                    write_headless_json_event(&headless_json::HeadlessEvent::RateLimit {
                        reset_at: reset_at_display,
                        reset_label,
                        seconds_until_reset: secs_until_reset,
                        auto_resuming,
                        server_message,
                    })?;
                    continue;
                }
                let is_coding_plan = !reset_at_display.is_empty() || !reset_label.is_empty();
                if auto_resuming {
                    eprintln!(
                        "{}",
                        t(Msg::CliRateLimitedAutoContinuingS {
                            secs_until_reset: &secs_until_reset.unwrap_or(0).to_string()
                        })
                    );
                } else if !is_coding_plan {
                    let reason = match server_message.as_deref() {
                        Some(message) if !message.trim().is_empty() => {
                            format!(" — {}", message.trim())
                        }
                        _ => String::new(),
                    };
                    match secs_until_reset {
                        Some(seconds) => eprintln!(
                            "{}",
                            t(Msg::CliRateLimitedHttpRetryLaterS {
                                reason: &reason.to_string(),
                                seconds: &seconds.to_string()
                            })
                        ),
                        None => {
                            eprintln!(
                                "{}",
                                t(Msg::CliRateLimitedHttpPausedRetryLater {
                                    reason: &reason.to_string()
                                })
                            )
                        }
                    }
                } else if !reset_at_display.is_empty() {
                    eprintln!(
                        "{}",
                        t(Msg::CliRateLimitedHWindowExhaustedResets {
                            reset_at_display: &reset_at_display.to_string()
                        })
                    );
                } else if let Some(seconds) = secs_until_reset {
                    eprintln!(
                        "{}",
                        t(Msg::CliRateLimitedHWindowExhaustedResets2 {
                            seconds: &seconds.to_string()
                        })
                    );
                } else {
                    eprintln!("{}", t(Msg::CliRateLimitedHWindowExhaustedPaused));
                }
            }
            CodingRuntimeEvent::Request(request) => {
                if atomcode_capabilities::tools::request_user_input::is_continued_question(
                    &request.kind,
                    &request.payload,
                ) {
                    // An unattended driver has no new human answer to deliver.
                    continue;
                }
                let response = if request.kind == APPROVAL_KIND {
                    let explicit = request.payload["requires_explicit_approval"] == true;
                    serde_json::from_value::<ApprovalRequest>(request.payload)
                        .ok()
                        .map(|approval| {
                            if !explicit
                                && headless_auto_approve(
                                    strict_unattended,
                                    skip_permissions,
                                    &approval.tool,
                                )
                            {
                                eprintln!(
                                    "{}",
                                    t(Msg::CliHeadlessAutoApproved {
                                        tool: &approval.tool.to_string()
                                    })
                                );
                                ApprovalResponse::allow()
                            } else {
                                had_denial = true;
                                eprintln!(
                                    "{}",
                                    t(Msg::CliDeniedRequiresInteractiveApproval {
                                        tool: &approval.tool.to_string()
                                    })
                                );
                                // Skipping permissions does not cover these, so
                                // say what does.
                                let why = approval.reason.filter(|_| explicit);
                                for line in why.iter().flat_map(|why| why.lines()) {
                                    eprintln!("[denied] {line}");
                                }
                                ApprovalResponse::deny()
                            }
                        })
                } else {
                    None
                };
                let value = response
                    .and_then(|response| serde_json::to_value(response).ok())
                    .unwrap_or(serde_json::Value::Null);
                let _ = handle.respond(request.id, value).await;
            }
            CodingRuntimeEvent::CompactionFinished { completion } => {
                if let atomcode_coding::runtime::CompactionCompletion::Completed(outcome) =
                    completion
                {
                    if let Some(message) = outcome.diagnostic_message() {
                        eprintln!("[compact] {message}");
                    } else if outcome.committed {
                        eprintln!(
                            "[compact] {}",
                            atomcode_config::i18n::format_compaction_mark(
                                outcome.removed_messages,
                                outcome.estimated_tokens_before,
                                outcome.estimated_tokens_after
                            )
                        );
                    }
                }
            }
            CodingRuntimeEvent::TurnFinished(completion) => {
                saw_turn_terminal = true;
                close_native_thinking(&mut thinking_line_open);
                let reason = match &completion {
                    TurnCompletion::Completed { reason, .. }
                    | TurnCompletion::SnapshotUnavailable { reason, .. } => *reason,
                };
                if !jsonl && !last_text_ended_with_newline {
                    println!();
                    io::stdout().flush()?;
                }
                atomcode_capabilities::notify::notify_turn_finished(
                    &notifications_cfg,
                    atomcode_capabilities::notify::TurnNotification {
                        duration: started.elapsed(),
                        turn_count: rounds,
                        tool_call_count: tool_calls,
                        total_tokens: Some(total_tokens),
                        stop_reason: headless_completion_notify_reason(&completion),
                        working_dir: Some(&working_dir),
                    },
                );
                if verbose {
                    eprintln!(
                        "[done] {:.1}s tokens={} turns={} tool_calls={}{}",
                        started.elapsed().as_secs_f64(),
                        atomcode_config::i18n::fmt_tokens(total_tokens),
                        rounds,
                        tool_calls,
                        match &completion {
                            TurnCompletion::Completed { .. } if reason == StopReason::Stopped =>
                                String::new(),
                            TurnCompletion::Completed { .. } => {
                                format!(" stopped={reason:?}")
                            }
                            TurnCompletion::SnapshotUnavailable { error, .. } => format!(
                                " completion=SnapshotUnavailable reason={reason:?} error={}",
                                error.message
                            ),
                        }
                    );
                }
                exit_code = headless_completion_exit_code(&completion, exit_code);
                exit_code = headless_denial_exit_code(exit_code, had_denial);
                if jsonl {
                    let snapshot_error = match &completion {
                        TurnCompletion::Completed { .. } => None,
                        TurnCompletion::SnapshotUnavailable { error, .. } => {
                            Some(error.message.clone())
                        }
                    };
                    write_headless_json_event(&headless_json::HeadlessEvent::TurnCompleted {
                        stop_reason: reason,
                        exit_code,
                        duration_ms: started.elapsed().as_millis() as u64,
                        rounds,
                        tool_calls,
                        total_tokens,
                        prompt_tokens,
                        completion_tokens,
                        cached_tokens,
                        cache_hit_rate: if prompt_tokens == 0 {
                            None
                        } else {
                            Some(cached_tokens as f64 / prompt_tokens as f64)
                        },
                        ttft_ms,
                        snapshot_error,
                    })?;
                }
                break;
            }
            CodingRuntimeEvent::RuntimeStopped(_) => {
                exit_code = exit_code.max(1);
                break;
            }
            _ => {}
        }
    }
    if !saw_turn_terminal {
        exit_code = exit_code.max(1);
        if jsonl {
            write_headless_json_event(&headless_json::HeadlessEvent::RunFailed {
                exit_code,
                message: t(Msg::CliRuntimeStoppedBeforeTurnTerminal).into(),
            })?;
        }
    }
    let _ = handle.shutdown().await;
    let _ = task.await;
    if exit_code != 0 && exit_code != 130 && failure_diagnostic.is_none() {
        failure_diagnostic = Some(t(Msg::CliRunFailedSeeExecutionSessionDetails).into());
    }
    Ok((exit_code, captured, failure_diagnostic))
}

/// Seed bootstrap and capability setup share the same local service as the TUI.
/// Where our configuration lives.
///
/// The host owns this path. `--config` wins when it is given, the same way it
/// does everywhere else in this binary (`main.rs:1801`); otherwise it is the
/// default location — the same file `atomcode login` writes to.
fn cli_config_path(cli_config: Option<&std::path::Path>) -> std::path::PathBuf {
    match cli_config {
        Some(path) => path.to_path_buf(),
        None => atomcode_config::config::Config::default_path(),
    }
}

async fn run_import_command(
    json: bool,
    apply: bool,
    yes: bool,
    cli_config: Option<&std::path::Path>,
) -> i32 {
    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    let project = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let dirs = atomcode_coding::config::product_dirs_from_env();
    let config_path = cli_config_path(cli_config);
    let ctx = atomcode::import_cmd::scan_context(&home, &project, dirs, &config_path);
    let sources = atomcode_capabilities::migration::builtin_sources();
    if !apply {
        let (mut report, drafts) =
            atomcode_capabilities::migration::scan_with_provider_drafts(&sources, &ctx);
        atomcode::import_cmd::mark_already_imported(&mut report, &drafts, &config_path);
        println!("{}", atomcode::import_cmd::render(&report, json));
        return 0;
    }

    // Phase two: provider accounts. `--apply` without `--yes` asks per item.
    match atomcode::import_cmd::apply_provider_accounts(
        &sources,
        &ctx,
        yes,
        &config_path,
        std::io::IsTerminal::is_terminal(&std::io::stdin()),
    ) {
        Ok((text, skipped)) => {
            println!("{text}");
            // Something was left out on purpose: that is not a success.
            if skipped > 0 {
                1
            } else {
                0
            }
        }
        Err(error) => {
            eprintln!(
                "{}",
                t(Msg::CliImport {
                    error: &error.to_string()
                })
            );
            1
        }
    }
}

async fn run_setup_command(
    force: bool,
    check: bool,
    install: Option<&str>,
    yes: bool,
    config_path: std::path::PathBuf,
) -> i32 {
    let result: anyhow::Result<()> = async {
        use atomcode_capabilities::setup;
        let root = std::env::current_dir()?;
        let dirs = atomcode_coding::config::product_dirs_from_env();
        let service = atomcode::project_setup::ProjectSetup {
            root: root.clone(),
            dirs: dirs.clone(),
            config_path,
        };
        if let Some(id) = install {
            let plan = service.plan(id).await?;
            println!("{}", plan.detail);
            if !yes {
                println!("{} setup --install {id} --yes", env!("CARGO_BIN_NAME"));
                return Ok(());
            }
            let result = tokio::select! {
                result = service.apply(id, &plan.token) => result?,
                _ = tokio::signal::ctrl_c() => anyhow::bail!(t(Msg::CliSetupCancelledInspectPackageManagerBefore)),
            };
            println!("{result}");
            return Ok(());
        }
        if !check {
            let mut opts = setup::RunOptions::new(root, dirs);
            opts.force = force;
            let report = tokio::task::spawn_blocking(move || setup::run(opts)).await??;
            println!("{}", report.render_cli());
        }
        let report = service.check(force).await?;
        println!("{}", report.summary);
        for entry in report.entries {
            println!("\n{}: {}\n{}", entry.name, entry.status, entry.detail);
            if entry.installable {
                println!("  {} setup --install {}", env!("CARGO_BIN_NAME"), entry.id);
            }
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!(
                "{}",
                t(Msg::CliSetup {
                    error: &format!("{:#}", e)
                })
            );
            1
        }
    }
}

/// Handle subcommands (login, logout, status)
async fn handle_command(
    cmd: Commands,
    telemetry: &std::sync::Arc<Telemetry>,
    cli_config: Option<&std::path::Path>,
) -> Result<()> {
    // Subcommands never enter TUI, so tell the panic hook to skip terminal
    // cleanup — otherwise `disable_raw_mode` panics on Windows with
    // "initial console mode not set" because raw mode was never enabled.
    HEADLESS_MODE.store(true, Ordering::Relaxed);

    match cmd {
        Commands::Import { json, apply, yes } => {
            HEADLESS_MODE.store(true, Ordering::Relaxed);
            // The exit code is the command's own answer: "something was left
            // out" is not a success, and a script reading the exit code must
            // not be told everything went in when it did not. `handle_command`
            // speaks `Result<()>`, so the code leaves through the process
            // status — there is no other channel for it here.
            let exit_code = run_import_command(json, apply, yes, cli_config).await;
            std::process::exit(exit_code);
        }
        Commands::Login => {
            // `run()` intercepts Login (and its Codingplan alias) before
            // handle_command is called, running the full OAuth + setup
            // flow and falling through to the TUI. This arm is
            // unreachable in normal execution but kept defensive.
            unreachable!("Login is handled inline in run() before handle_command")
        }
        Commands::Resume { .. } => {
            // Resume falls through to the TUI/headless launch in run() before
            // handle_command is reached; kept defensive like the Login arm.
            unreachable!("Resume is handled inline in run() before handle_command")
        }
        Commands::Logout => {
            auth::logout(atomcode_coding::config::product_dirs_from_env().user())?;
            telemetry.set_account_id(None);
            println!("{}", t(Msg::CliYouLoggedOut));
            Ok(())
        }
        Commands::Model(_) | Commands::Usage { .. } => unreachable!("handled in async_main"),
        Commands::Sessions(_) => unreachable!("Sessions is handled in async_main"),
        Commands::Status { json: true } => unreachable!("JSON status is handled in async_main"),
        Commands::Status { json: false } => {
            if let Some(auth) =
                auth::get_stored_auth(atomcode_coding::config::product_dirs_from_env().user())
            {
                println!(
                    "{}",
                    t(Msg::CliLogged {
                        username: &auth.user.username.to_string(),
                        id: &auth.user.id.to_string()
                    })
                );
                if let Some(name) = auth.user.name {
                    println!("{}", t(Msg::CliUserName { name: &name }));
                }
                if let Some(email) = auth.user.email {
                    println!("{}", t(Msg::CliUserEmail { email: &email }));
                }
                println!(
                    "{}",
                    t(Msg::CliAuthFile {
                        user: &auth::auth_file_path(
                            atomcode_coding::config::product_dirs_from_env().user()
                        )
                        .display()
                        .to_string()
                    })
                );
            } else {
                println!("{}", t(Msg::CliLogged2));
                println!("{}", t(Msg::CliRunAtomcodeLoginAuthenticate));
            }
            Ok(())
        }
        Commands::Upgrade { force } => run_upgrade_cli(force).await,
        Commands::Rollback => run_rollback_cli(),
        Commands::Uninstall {
            yes,
            purge,
            keep_data,
            dry_run,
        } => uninstall::run(uninstall::Args {
            yes,
            purge,
            keep_data,
            dry_run,
        }),
        Commands::Codingplan => {
            // Hidden alias for Login — `run()` intercepts both before
            // handle_command is called, so this arm is unreachable.
            unreachable!("Codingplan is handled inline in run() before handle_command")
        }
        Commands::Telemetry { .. } => {
            unreachable!("Telemetry is handled inline in run() before handle_command")
        }
        Commands::Review(args) => {
            return review::review(args).await;
        }
        Commands::Daemon { .. } => {
            unreachable!("Daemon is handled inline in run() before handle_command")
        }
        Commands::Webui { .. } => {
            unreachable!("Webui is handled inline in run() before handle_command")
        }
        Commands::Setup { .. } => {
            unreachable!("Setup is handled inline in run() before handle_command")
        }
        Commands::Lsp(_) => unreachable!("Lsp is handled inline in run before handle_command"),
        Commands::Browser(sub) => browser_cmd::handle(sub).await,
        Commands::Cloud(sub) => cloud_cmd::handle(sub),
        Commands::GitAuth(sub) => git_auth_cmd::handle(sub).await,
        Commands::Grape(sub) => tokio::task::spawn_blocking(move || grape_cmd::handle(sub)).await?,
        Commands::Plugin(sub) => handle_plugin_cli(sub),
        Commands::Mcp(McpCli::Add {
            name,
            command,
            transport,
            headers,
            scope,
            global,
            dir,
        }) => {
            let project = (!global && !matches!(scope, Some(McpAddScope::User)))
                .then(|| resolve_working_dir(dir));
            let path = match &project {
                Some(project) => project.join(".mcp.json"),
                None => Config::config_dir().join("mcp.json"),
            };
            let (target, args) = command
                .split_first()
                .expect("clap requires a command or URL");
            match transport {
                McpAddTransport::Stdio => {
                    if !headers.is_empty() {
                        anyhow::bail!(t(Msg::CliHeaderRequiresTransportHttp));
                    }
                    merge_stdio_mcp_server_into_json_file(&path, &name, target, args)?;
                    println!(
                        "{}",
                        t(Msg::CliAddedMcpServerStdioArgS {
                            name: &format!("{:?}", name),
                            path: &path.display().to_string(),
                            target: &target.to_string(),
                            args: &args.len().to_string()
                        })
                    );
                }
                McpAddTransport::Http => {
                    if !args.is_empty() {
                        anyhow::bail!(t(Msg::CliTransportHttpRequiresExactlyOneUrl));
                    }
                    merge_http_mcp_server_into_json_file(&path, &name, target, &headers)?;
                    println!(
                        "{}",
                        t(Msg::CliAddedMcpServerHttpHeaderS {
                            name: &format!("{:?}", name),
                            path: &path.display().to_string(),
                            headers: &headers.len().to_string()
                        })
                    );
                    if !headers.is_empty() {
                        eprintln!("{}", t(Msg::CliHttpHeadersStoredJsonUseEnvironment));
                    }
                }
            }
            if let Some(project) = &project {
                record_added_server(project, &name);
            }
            Ok(())
        }
        Commands::Mcp(McpCli::AddGithubOauth { name, global, dir }) => {
            let base = resolve_working_dir(dir);
            let path = if global {
                Config::config_dir().join("mcp.json")
            } else {
                base.join(".mcp.json")
            };
            merge_http_oauth_mcp_server_into_json_file(
                &path,
                &name,
                "https://api.githubcopilot.com/mcp/",
                "github",
            )?;
            println!(
                "{}",
                t(Msg::CliAddedGithubOauthMcpServer {
                    name: &format!("{:?}", name),
                    path: &path.display().to_string()
                })
            );
            if !global {
                record_added_server(&base, &name);
            }
            Ok(())
        }
        Commands::Mcp(McpCli::Login {
            name,
            provider,
            client_id,
            client_secret_env,
            scopes,
        }) => {
            let configs = load_mcp_config(
                &std::env::current_dir()?,
                atomcode_coding::config::product_dirs_from_env().user(),
            )?;
            let server = configs
                .into_iter()
                .find(|config| config.name == name)
                .ok_or_else(|| {
                    anyhow::anyhow!(t(Msg::CliMcpServerNotFoundConfig {
                        name: &format!("{:?}", name)
                    }))
                })?;
            let is_github_server = matches!(
                &server.config,
                McpTransportConfig::Http {
                    auth: Some(McpHttpAuthConfig::OAuth(auth)),
                    ..
                } if auth.provider.as_deref() == Some("github")
            );
            let client_id = client_id.or_else(|| {
                if is_github_server && provider == "github" {
                    std::env::var("ATOMCODE_GITHUB_MCP_CLIENT_ID").ok()
                } else {
                    None
                }
            });
            // A terminal command: each step goes to the terminal as it starts.
            // The URL is the one that has to be readable — this is the fallback
            // for a browser that did not open — but which host is being asked
            // for metadata is what tells a slow network from a hung one.
            let token = login_mcp_oauth(
                &server,
                McpOAuthLoginOptions {
                    client_id,
                    client_secret_env,
                    scopes,
                },
                atomcode_coding::config::product_dirs_from_env().user(),
                &|step| match step {
                    McpOAuthStep::Asking { host } => {
                        println!(
                            "{}",
                            t(Msg::CliAskingOauthMetadata {
                                host: &host.to_string()
                            })
                        )
                    }
                    McpOAuthStep::WaitingForBrowser { url } => {
                        println!(
                            "{}",
                            t(Msg::CliBrowserDidnTOpenOpenUrl {
                                name: &format!("{:?}", name)
                            })
                        );
                        println!("  {url}");
                    }
                },
            )?;
            println!(
                "{}",
                t(Msg::CliSavedOauthTokenMcpServerScope {
                    provider: &token.provider.to_string(),
                    name: &format!("{:?}", name),
                    scopes: &token.scopes.len().to_string()
                })
            );
            Ok(())
        }
        Commands::Mcp(McpCli::Logout { name }) => {
            let removed =
                McpTokenStore::in_tree(atomcode_coding::config::product_dirs_from_env().user())
                    .delete_token(&name)?;
            if removed {
                println!(
                    "{}",
                    t(Msg::CliRemovedSavedOauthTokenMcpServer {
                        name: &format!("{:?}", name)
                    })
                );
            } else {
                println!(
                    "{}",
                    t(Msg::CliSavedOauthTokenFoundMcpServer {
                        name: &format!("{:?}", name)
                    })
                );
            }
            Ok(())
        }
        Commands::Acp | Commands::AcpLogin => {
            unreachable!("Acp is handled inline in run() before handle_command")
        }
        Commands::Completion(_) => {
            unreachable!("completion is handled before runtime startup")
        }
        Commands::Hooks(subcmd) => handle_hooks(subcmd).await,
        Commands::Skill(_) => {
            unreachable!("Skill is handled inline in async_main before handle_command")
        }
        Commands::Trust { yes, revoke } => {
            HEADLESS_MODE.store(true, Ordering::Relaxed);
            let config = Config::load(&Config::default_path()).unwrap_or_default();
            trust_cmd::run(
                &std::env::current_dir()?,
                &atomcode_coding::config::product_dirs_from_env(),
                dirs::home_dir().as_deref(),
                &config.skills.extra_dirs,
                yes,
                revoke,
            )
        }
        Commands::Schedule(_) => {
            unreachable!("Schedule is handled inline in run() so its exit code survives")
        }
        Commands::Askpass { .. } => {
            unreachable!("__askpass is handled early in run() before handle_command")
        }
    }
}

/// The person added this server to the project themselves: a project they trust
/// does not ask about it again. A record that cannot be written only means the
/// next start asks.
fn record_added_server(project: &std::path::Path, name: &str) {
    let dirs = atomcode_coding::config::product_dirs_from_env();
    if let Err(error) = atomcode_capabilities::mcp::trust::record_server(project, dirs.user(), name)
    {
        tracing::debug!(%error, "could not record an added MCP server");
    }
}

/// One line of `atomcode hooks list/paths`: a hooks file and what reading it came to.
/// `word` filled up to the twenty cells of the table's first column.
fn column(word: &str) -> String {
    let cells: usize = word.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
    format!("{word}{}", " ".repeat(20_usize.saturating_sub(cells)))
}

fn hooks_file_line(
    label: &str,
    path: &std::path::Path,
    status: &atomcode_capabilities::cc_hooks::HooksFileStatus,
) -> String {
    use atomcode_capabilities::cc_hooks::HooksFileStatus;
    let path = path.display();
    match status {
        HooksFileStatus::Missing => t(Msg::CliNotFound {
            label: &label.to_string(),
            path: &path.to_string(),
        })
        .into_owned(),
        HooksFileStatus::Unreadable { error } => t(Msg::CliCannotReadNoneHooksRun {
            label: &label.to_string(),
            path: &path.to_string(),
            error: &error.to_string(),
        })
        .into_owned(),
        HooksFileStatus::Malformed { error } => t(Msg::CliParseErrorNoneHooksRun {
            label: &label.to_string(),
            path: &path.to_string(),
            error: &error.to_string(),
        })
        .into_owned(),
        HooksFileStatus::Loaded {
            hooks,
            disabled,
            unknown_events,
        } => {
            let mut counts = if *hooks == 1 {
                t(Msg::CliHooksOne)
            } else {
                t(Msg::CliHooksCount {
                    hooks: &hooks.to_string(),
                })
            };
            if *disabled > 0 {
                counts = t(Msg::CliHooksDisabled {
                    counts: &counts,
                    disabled: &disabled.to_string(),
                });
            }
            if unknown_events.is_empty() {
                return t(Msg::CliHooksFileLoaded {
                    label,
                    path: &path.to_string(),
                    counts: &counts,
                })
                .into_owned();
            }
            let names = unknown_events
                .iter()
                .map(|event| format!("\"{event}\""))
                .collect::<Vec<_>>()
                .join(", ");
            t(Msg::CliSkippedUnknownEventNotRun {
                label: &label.to_string(),
                path: &path.to_string(),
                counts: &counts.to_string(),
                names: &names.to_string(),
            })
            .into_owned()
        }
    }
}

/// Handle hooks subcommands.
///
/// Reports and tests the CC-compatible external hooks the LIVE runtime actually
/// runs (`atomcode_capabilities::cc_hooks`: `$ATOMCODE_HOME/hooks.json` +
/// `<project>/.hooks.json`). The legacy v1 engine (TOML script / webhook / built-in
/// hooks) no longer fires at runtime, so it is intentionally not surfaced here.
async fn handle_hooks(cmd: HookCommands) -> Result<()> {
    use atomcode_capabilities::cc_hooks::{
        global_hooks_path, hooks_file_status, load_hooks_config, project_hooks_path,
        run_hook_for_test, HookEvent,
    };
    HEADLESS_MODE.store(true, Ordering::Relaxed);

    let cwd = std::env::current_dir().unwrap_or_default();

    // CC hook event → its display / payload name.
    fn event_name(e: HookEvent) -> &'static str {
        match e {
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::PostToolUseFailure => "PostToolUseFailure",
            HookEvent::PermissionRequest => "PermissionRequest",
            HookEvent::SessionStart => "SessionStart",
            HookEvent::SessionEnd => "SessionEnd",
            HookEvent::UserPromptSubmit => "UserPromptSubmit",
            HookEvent::Stop => "Stop",
            HookEvent::StopFailure => "StopFailure",
        }
    }

    // Display the EXACT files cc_hooks loads — via cc_hooks' own resolver, not
    // `Config::config_dir()` (which is sudo-aware and would diverge from what the
    // hook loader actually reads under `sudo`, turning the diagnostic into a lie).
    // Each file is shown with what reading it came to, not just whether it exists: a
    // file that is there but does not parse runs none of its hooks, and a bare ✓
    // beside it read as "loaded".
    let project_hooks = project_hooks_path(&cwd);
    let print_paths = || {
        match Some(global_hooks_path(
            atomcode_coding::config::product_dirs_from_env().user(),
        )) {
            Some(g) => println!(
                "{}",
                hooks_file_line(&t(Msg::CliHooksGlobal), &g, &hooks_file_status(&g))
            ),
            None => println!("{}", t(Msg::CliGlobalNoHomeDirectory)),
        }
        println!(
            "{}",
            hooks_file_line(
                &t(Msg::CliHooksProject),
                &project_hooks,
                &hooks_file_status(&project_hooks)
            )
        );
        let withheld = atomcode_capabilities::cc_hooks::load_project_hooks(
            &cwd,
            atomcode_coding::config::product_dirs_from_env().user(),
        )
        .withheld
        .len();
        if withheld > 0 {
            println!(
                "{}",
                t(Msg::CliProjectHookSAuthorizedLoadedRun {
                    withheld: &withheld.to_string()
                })
            );
        }
    };

    match cmd {
        HookCommands::List => {
            let hooks = load_hooks_config(
                &cwd,
                atomcode_coding::config::product_dirs_from_env().user(),
            );
            println!("{}", t(Msg::CliLoadedHooks));
            println!("─────────────────────────────────────────────");
            if hooks.is_empty() {
                println!("{}", t(Msg::CliHooksLoaded));
            } else {
                let mut by_event: std::collections::BTreeMap<&str, usize> =
                    std::collections::BTreeMap::new();
                for h in &hooks {
                    *by_event.entry(event_name(h.event)).or_insert(0) += 1;
                }
                println!(
                    "  {} {:>5}",
                    column(&t(Msg::CliHookEvent)),
                    t(Msg::CliHookCount)
                );
                println!("  {:<20} {:>5}", "─".repeat(20), "─".repeat(5));
                for (ev, n) in &by_event {
                    println!("  {:<20} {:>5}", ev, n);
                }
                println!("  {:<20} {:>5}", "─".repeat(20), "─".repeat(5));
                println!("  {} {:>5}", column(&t(Msg::CliHookTotal)), hooks.len());
            }
            println!("{}", t(Msg::CliHookConfigFiles));
            println!("─────────────────────────────────────────────");
            print_paths();
            println!();

            let untrusted: Vec<_> =
                atomcode_capabilities::plugin::installed_plugin_hook_trust_status(
                    &atomcode_coding::config::product_dirs_from_env(),
                )
                .into_iter()
                .filter(|s| !s.trusted)
                .collect();
            if !untrusted.is_empty() {
                println!("{}", t(Msg::UntrustedHooksHeader));
                for s in &untrusted {
                    if s.hash.starts_with("invalid:") {
                        println!(
                            "{}",
                            t(Msg::UntrustedHooksInvalid {
                                plugin: &s.plugin_id,
                                hash: &s.hash,
                            })
                        );
                        continue;
                    }
                    println!(
                        "{}",
                        t(Msg::UntrustedHooksLine {
                            plugin: &s.plugin,
                            count: s.hook_count,
                            events: &s.events.join(", "),
                        })
                    );
                }
                println!();
            }
            Ok(())
        }
        HookCommands::Test { name } => {
            let hooks = load_hooks_config(
                &cwd,
                atomcode_coding::config::product_dirs_from_env().user(),
            );
            // cc_hooks hooks carry no name — match by event name or a command substring.
            let found = hooks.iter().find(|h| {
                event_name(h.event).eq_ignore_ascii_case(&name) || h.command.contains(&name)
            });
            match found {
                None => {
                    println!(
                        "{}",
                        t(Msg::CliHookMatchingFound {
                            name: &name.to_string()
                        })
                    );
                    if hooks.is_empty() {
                        println!("{}", t(Msg::CliHooksLoadedCheckHooksJsonHooks));
                    } else {
                        println!("{}", t(Msg::CliAvailableHooksTestEventNameCommand));
                        for h in &hooks {
                            println!("  🔹 {:<16} {}", event_name(h.event), h.command);
                        }
                    }
                }
                Some(hook) => {
                    println!(
                        "{}",
                        t(Msg::CliTestingHook {
                            event: &event_name(hook.event).to_string()
                        })
                    );
                    println!(
                        "{}",
                        t(Msg::CliHookCommand {
                            command: &hook.command
                        })
                    );
                    println!(
                        "{}",
                        t(Msg::CliHookTimeout {
                            ms: &hook.timeout_ms.to_string()
                        })
                    );
                    if let Some(ref m) = hook.matcher {
                        println!("{}", t(Msg::CliHookMatcher { matcher: m }));
                    }
                    println!();
                    // CC stdin payload — event-shaped to MATCH what the live runtime pipes
                    // (see cc_hooks lifecycle methods): only tool events carry tool fields,
                    // PostToolUse carries `tool_response`, UserPromptSubmit carries `prompt`.
                    let payload =
                        atomcode_capabilities::cc_hooks::inspection::test_payload(hook.event, &cwd);
                    let start = std::time::Instant::now();
                    match run_hook_for_test(hook, &cwd, &payload).await {
                        Some(out) => {
                            println!("{}", t(Msg::CliHookResult));
                            println!(
                                "{}",
                                t(Msg::CliHookDuration {
                                    time: &format!("{:?}", start.elapsed())
                                })
                            );
                            // CC exit-code contract: 0 = ok, 2 = DELIBERATE block (not a
                            // failure), other/signal = the hook broke.
                            let (label, detail) = match out.exit_code {
                                Some(0) => {
                                    (t(Msg::CliHookSuccess), t(Msg::CliExitCode2).into_owned())
                                }
                                Some(2) => (
                                    t(Msg::CliHookBlock),
                                    t(Msg::CliExitCodeHookRequestedBlockCc).into_owned(),
                                ),
                                Some(c) => (
                                    t(Msg::CliHookFailure),
                                    t(Msg::CliExitCode { c: &c.to_string() }).into_owned(),
                                ),
                                None => (
                                    t(Msg::CliHookFailure),
                                    t(Msg::CliTerminatedSignal).into_owned(),
                                ),
                            };
                            println!(
                                "{}",
                                t(Msg::CliHookStatus {
                                    status: &label,
                                    detail: &detail
                                })
                            );
                            if !out.stdout.is_empty() {
                                println!("  ── stdout ──");
                                for l in out.stdout.trim_end().lines() {
                                    println!("  │ {}", l);
                                }
                            }
                            if !out.stderr.is_empty() {
                                println!("  ── stderr ──");
                                for l in out.stderr.trim_end().lines() {
                                    println!("  │ {}", l);
                                }
                            }
                        }
                        None => {
                            println!("{}", t(Msg::CliHookResult));
                            println!(
                                "{}",
                                t(Msg::CliHookCompleteTimedOutMsFailed {
                                    timeout_ms: &hook.timeout_ms.to_string()
                                })
                            );
                        }
                    }
                }
            }
            Ok(())
        }
        HookCommands::Paths => {
            println!("{}", t(Msg::CliHookConfigFiles));
            println!("─────────────────────────────────────────────");
            print_paths();
            println!("{}", t(Msg::CliDocumentation));
            println!("─────────────────────────────────────────────");
            println!("{}", t(Msg::CliDocsHooksMdHookUsageGuide));
            println!();
            Ok(())
        }
    }
}

/// Dispatch `atomcode plugin ...` subcommands. Each branch calls the same
/// `atomcode_capabilities::plugin::*` API the TUI's `/plugin` slash command uses, so
/// CLI installs and TUI installs share state under `$ATOMCODE_HOME/plugins/`.
fn handle_plugin_cli(sub: PluginCli) -> Result<()> {
    use atomcode_capabilities::plugin::{installer, marketplace};
    match sub {
        PluginCli::InstallDshRuntime => {
            atomcode_capabilities::plugin::dsh_trust::install_runtime(
                &atomcode_coding::config::product_dirs_from_env(),
            )?;
            println!("{}", t(Msg::CliPinnedDshRuntimeReady));
            Ok(())
        }
        PluginCli::Marketplace(MarketplaceCli::DshIndex { url }) => {
            let index = atomcode_capabilities::plugin::dsh_trust::manage(
                &atomcode_coding::config::product_dirs_from_env(),
                "index",
                &url,
            )?;
            println!("{index}");
            Ok(())
        }
        PluginCli::Marketplace(MarketplaceCli::Add { url }) => {
            let info = marketplace::add_marketplace(
                &atomcode_coding::config::product_dirs_from_env(),
                &url,
            )
            .map_err(|e| {
                let mut said = format!("{e:#}");
                if let Some(found) = e.downcast_ref::<marketplace::FoundOnPlatform>() {
                    said.push('\n');
                    said.push_str(&t(Msg::CliMarketplaceAddFound { url: &found.url }));
                }
                anyhow::anyhow!(t(Msg::CliAddMarketplace { error: &said }))
            })?;
            println!(
                "{}",
                t(Msg::CliMarketplaceAddedPlugins {
                    name: &info.name.to_string(),
                    source: &info.source,
                    git_commit: &(&info.git_commit[..7.min(info.git_commit.len())]).to_string(),
                    plugins: &info.plugins.len().to_string()
                })
            );
            Ok(())
        }
        PluginCli::Marketplace(MarketplaceCli::Remove { name }) => {
            marketplace::remove_marketplace(
                &atomcode_coding::config::product_dirs_from_env(),
                &name,
            )
            .map_err(|e| {
                anyhow::anyhow!(t(Msg::CliRemoveMarketplace {
                    error: &format!("{:#}", e)
                }))
            })?;
            println!(
                "{}",
                t(Msg::CliMarketplaceRemoved {
                    name: &name.to_string()
                })
            );
            Ok(())
        }
        PluginCli::Marketplace(MarketplaceCli::Update { name }) => {
            let info = marketplace::update_marketplace(
                &atomcode_coding::config::product_dirs_from_env(),
                &name,
            )
            .map_err(|e| {
                anyhow::anyhow!(t(Msg::CliUpdateMarketplace {
                    error: &format!("{:#}", e)
                }))
            })?;
            println!(
                "{}",
                t(Msg::CliMarketplaceUpdated {
                    name: &info.name.to_string(),
                    git_commit: &(&info.git_commit[..7.min(info.git_commit.len())]).to_string()
                })
            );
            Ok(())
        }
        PluginCli::Marketplace(MarketplaceCli::List) => {
            let items =
                marketplace::list_marketplaces(&atomcode_coding::config::product_dirs_from_env())?;
            if items.is_empty() {
                println!("{}", t(Msg::CliNoMarketplacesRegistered));
            } else {
                for m in items {
                    println!(
                        "{}",
                        t(Msg::CliMarketplaceLine {
                            name: &m.name,
                            source: &m.source.to_string(),
                            commit: &m.git_commit[..7.min(m.git_commit.len())],
                            plugins: &m.plugins.len().to_string(),
                        })
                    );
                }
            }
            Ok(())
        }
        PluginCli::Install {
            spec,
            approved_builds,
        } => {
            if let Some(bundle) = spec.strip_prefix("dsh:") {
                println!(
                    "{}",
                    atomcode_capabilities::plugin::dsh_trust::install(
                        &atomcode_coding::config::product_dirs_from_env(),
                        bundle,
                        &approved_builds
                    )?
                );
                return Ok(());
            }
            anyhow::ensure!(
                approved_builds.is_empty(),
                t(Msg::CliApproveBuildRequiresDshInstallation)
            );
            let installed_plugin_name: String;
            match parse_plugin_spec(&spec)? {
                PluginSpec::Qualified {
                    plugin,
                    marketplace: mp,
                } => {
                    let info = installer::install(
                        &atomcode_coding::config::product_dirs_from_env(),
                        &plugin,
                        &mp,
                        atomcode_capabilities::plugin::InstallScope::User,
                    )
                    .map_err(|e| anyhow::anyhow!("install: {:#}", e))?;
                    println!(
                        "{}",
                        t(Msg::CliInstalled {
                            plugin: &info.plugin.to_string(),
                            marketplace: &info.marketplace.to_string()
                        })
                    );
                    installed_plugin_name = info.plugin;
                }
                PluginSpec::Bare { plugin } => {
                    match installer::resolve_plugin_marketplace(
                        &atomcode_coding::config::product_dirs_from_env(),
                        &plugin,
                    )
                    .map_err(|e| anyhow::anyhow!("resolve: {:#}", e))?
                    {
                        matches if matches.len() == 1 => {
                            let m = &matches[0];
                            let mp = m.marketplace.clone();
                            let resolved_plugin = m.plugin.clone();
                            let info = installer::install(
                                &atomcode_coding::config::product_dirs_from_env(),
                                &resolved_plugin,
                                &mp,
                                atomcode_capabilities::plugin::InstallScope::User,
                            )
                            .map_err(|e| anyhow::anyhow!("install: {:#}", e))?;
                            println!(
                                "{}",
                                t(Msg::CliInstalled {
                                    plugin: &info.plugin.to_string(),
                                    marketplace: &info.marketplace.to_string()
                                })
                            );
                            installed_plugin_name = info.plugin;
                        }
                        matches if matches.len() > 1 => {
                            let mut msg = t(Msg::CliPluginFoundMultipleMarketplacesPleaseSpecify {
                                plugin: &plugin.to_string(),
                            })
                            .into_owned();
                            for m in &matches {
                                msg.push_str(&format!(
                                    "  atomcode plugin install {}@{}\n",
                                    m.plugin, m.marketplace
                                ));
                            }
                            anyhow::bail!(msg.trim().to_string());
                        }
                        _ => {
                            anyhow::bail!(t(Msg::CliPluginNotFoundAnyMarketplace {
                                plugin: &plugin.to_string()
                            }));
                        }
                    }
                }
            }
            // Surface untrusted hooks for the freshly-installed plugin only — they
            // will NOT run until the user trusts them (loaded-code trust gate).
            // Filtered by `info.plugin` (the canonical plugin name returned by the
            // installer) so pre-existing untrusted plugins don't produce spurious output.
            for s in atomcode_capabilities::plugin::installed_plugin_hook_trust_status(
                &atomcode_coding::config::product_dirs_from_env(),
            ) {
                if !s.trusted && s.plugin == installed_plugin_name {
                    println!(
                        "{}",
                        t(Msg::CliPluginShipsHookSTheyRun {
                            plugin: &s.plugin.to_string(),
                            hook_count: &s.hook_count.to_string(),
                            events: &s.events.join(", ").to_string()
                        })
                    );
                }
            }
            Ok(())
        }
        PluginCli::Uninstall { spec } => {
            if let Some(bundle) = spec.strip_prefix("dsh:") {
                println!(
                    "{}",
                    atomcode_capabilities::plugin::dsh_trust::manage(
                        &atomcode_coding::config::product_dirs_from_env(),
                        "uninstall",
                        bundle
                    )?
                );
                return Ok(());
            }
            match parse_plugin_spec(&spec)? {
                PluginSpec::Qualified {
                    plugin,
                    marketplace: mp,
                } => {
                    installer::uninstall(
                        &atomcode_coding::config::product_dirs_from_env(),
                        &plugin,
                        &mp,
                        atomcode_capabilities::plugin::InstallScope::User,
                    )
                    .map_err(|e| anyhow::anyhow!("uninstall: {:#}", e))?;
                    println!(
                        "{}",
                        t(Msg::CliUninstalled {
                            plugin: &plugin.to_string(),
                            mp: &mp.to_string()
                        })
                    );
                }
                PluginSpec::Bare { plugin } => {
                    let installed = installer::list_installed(
                        &atomcode_coding::config::product_dirs_from_env(),
                    )
                    .unwrap_or_default();
                    let matches: Vec<_> = installed
                        .into_iter()
                        .filter(|p| {
                            p.plugin == plugin
                                || p.plugin
                                    == atomcode_capabilities::plugin::marketplace::sanitize_name(
                                        &plugin,
                                    )
                        })
                        .collect();
                    match matches.len() {
                        0 => anyhow::bail!(t(Msg::CliPluginNotInstalled {
                            plugin: &plugin.to_string()
                        })),
                        1 => {
                            let p = &matches[0];
                            installer::uninstall(
                                &atomcode_coding::config::product_dirs_from_env(),
                                &p.plugin,
                                &p.marketplace,
                                p.scope.clone(),
                            )
                            .map_err(|e| anyhow::anyhow!("uninstall: {:#}", e))?;
                            println!(
                                "{}",
                                t(Msg::CliUninstalled2 {
                                    plugin: &p.plugin.to_string(),
                                    marketplace: &p.marketplace.to_string()
                                })
                            );
                        }
                        _ => {
                            let mut msg =
                                t(Msg::CliPluginInstalledMultipleMarketplacesPleaseSpecify {
                                    plugin: &plugin.to_string(),
                                })
                                .into_owned();
                            for p in &matches {
                                msg.push_str(&format!(
                                    "  {}@{} ({})\n",
                                    p.plugin, p.marketplace, p.scope
                                ));
                            }
                            msg.push_str(&t(Msg::CliUsePluginSelectInstallationScopeRemove));
                            anyhow::bail!(msg.trim().to_string());
                        }
                    }
                }
            }
            Ok(())
        }
        PluginCli::AllowDshModel { package } => {
            atomcode_capabilities::plugin::dsh_trust::set_model_access(
                &atomcode_coding::config::product_dirs_from_env(),
                &package,
                true,
            )?;
            println!(
                "{}",
                atomcode_i18n::product::t(atomcode_i18n::product::Msg::PluginDshModelAllowed {
                    package: &package,
                })
            );
            Ok(())
        }
        PluginCli::DenyDshModel { package } => {
            atomcode_capabilities::plugin::dsh_trust::set_model_access(
                &atomcode_coding::config::product_dirs_from_env(),
                &package,
                false,
            )?;
            println!(
                "{}",
                atomcode_i18n::product::t(atomcode_i18n::product::Msg::PluginDshModelRevoked {
                    package: &package
                })
            );
            Ok(())
        }
        PluginCli::Trust { name, digest } => {
            if let Some(package) = name.strip_prefix("dsh:") {
                use atomcode_capabilities::plugin::dsh_trust;
                let dirs = atomcode_coding::config::product_dirs_from_env();
                let digest = match digest.as_deref() {
                    Some(expected) => dsh_trust::trust_for_digest(&dirs, package, expected)?,
                    // Naming the package on the command line approves what is
                    // installed now; the printed digest says what that was.
                    None => dsh_trust::trust(&dirs, package)?,
                };
                println!(
                    "{}",
                    atomcode_i18n::product::t(atomcode_i18n::product::Msg::PluginDshTrusted {
                        package: &package,
                        digest: &digest,
                    })
                );
                return Ok(());
            }
            anyhow::ensure!(digest.is_none(), t(Msg::CliDigestAppliesDshPackagesDshNpm));
            let status = atomcode_capabilities::plugin::installed_plugin_hook_trust_status(
                &atomcode_coding::config::product_dirs_from_env(),
            );
            let matches: Vec<_> = if name.contains('@') {
                status.iter().filter(|s| s.plugin_id == name).collect()
            } else {
                status.iter().filter(|s| s.plugin == name).collect()
            };
            match matches.as_slice() {
                [] => anyhow::bail!(t(Msg::CliPluginNoHooksNotInstalled {
                    name: &name.to_string()
                })),
                [s] => {
                    atomcode_capabilities::plugin::hook_trust::trust(
                        atomcode_coding::config::product_dirs_from_env().user(),
                        &s.plugin_id,
                        &s.hash,
                    )?;
                    println!(
                        "{}",
                        atomcode_i18n::product::t(
                            atomcode_i18n::product::Msg::PluginHooksTrusted {
                                hooks: s.hook_count,
                                name: &name,
                                events: &s.events.join(", "),
                            }
                        )
                    );
                }
                many => {
                    let mut msg = t(Msg::CliPluginHooksMultipleInstallations {
                        name: &name.to_string(),
                    })
                    .into_owned();
                    for s in many {
                        msg.push_str(&format!("  {}@{} ({})\n", s.plugin, s.marketplace, s.scope));
                    }
                    msg.push_str(&t(Msg::CliUsePluginInspectInstallationScopes));
                    anyhow::bail!(msg);
                }
            }
            Ok(())
        }
        PluginCli::Untrust { name } => {
            if let Some(package) = name.strip_prefix("dsh:") {
                atomcode_capabilities::plugin::dsh_trust::untrust(
                    &atomcode_coding::config::product_dirs_from_env(),
                    package,
                )?;
                println!(
                    "{}",
                    atomcode_i18n::product::t(atomcode_i18n::product::Msg::PluginDshTrustRevoked {
                        package,
                    })
                );
                return Ok(());
            }
            let status = atomcode_capabilities::plugin::installed_plugin_hook_trust_status(
                &atomcode_coding::config::product_dirs_from_env(),
            );
            let matches: Vec<_> = if name.contains('@') {
                status.iter().filter(|s| s.plugin_id == name).collect()
            } else {
                status.iter().filter(|s| s.plugin == name).collect()
            };
            match matches.as_slice() {
                [] => anyhow::bail!(t(Msg::CliPluginNoHooksNotInstalled {
                    name: &name.to_string()
                })),
                [s] => {
                    atomcode_capabilities::plugin::hook_trust::untrust(
                        atomcode_coding::config::product_dirs_from_env().user(),
                        &s.plugin_id,
                    )?;
                    println!("{}", t(Msg::UntrustedHooksUntrusted { name: &name }));
                }
                many => {
                    let mut msg = t(Msg::CliPluginHooksMultipleInstallations {
                        name: &name.to_string(),
                    })
                    .into_owned();
                    for s in many {
                        msg.push_str(&format!("  {}@{} ({})\n", s.plugin, s.marketplace, s.scope));
                    }
                    msg.push_str(&t(Msg::CliUsePluginInspectInstallationScopes));
                    anyhow::bail!(msg);
                }
            }
            Ok(())
        }
        PluginCli::List => {
            let dirs = atomcode_coding::config::product_dirs_from_env();
            let items = installer::list_installed(&dirs)?;
            let bundles = atomcode_coding::dsh_packages(&dirs).map_err(anyhow::Error::msg)?;
            if items.is_empty() && bundles.is_empty() {
                println!("{}", t(Msg::CliNoInstalledPlugins));
            } else {
                for p in items {
                    println!("  {}@{}  {}", p.plugin, p.marketplace, p.plugin_dir);
                }
            }
            for bundle in bundles {
                let status = match bundle.error {
                    Some(error) => t(Msg::CliUnavailable {
                        reason: &error.escape_debug().to_string(),
                    })
                    .into_owned(),
                    None if bundle.trusted => {
                        atomcode_i18n::screen::t(atomcode_i18n::screen::Msg::TrustStatusTrusted)
                            .into_owned()
                    }
                    None => t(Msg::CliRequiresTrust).into_owned(),
                };
                println!("  dsh:{}  {status}", bundle.name.escape_debug());
                if let Some(digest) = &bundle.installed_digest {
                    println!(
                        "{}",
                        t(Msg::CliDigest {
                            digest: &digest.to_string()
                        })
                    );
                }
                if bundle.missing_runtime {
                    use atomcode_i18n::screen::{t, Msg};
                    println!("    {}", t(Msg::DshRuntimeMissing));
                }
                for state in bundle.runtime {
                    println!("    {}", state.escape_debug());
                }
            }
            Ok(())
        }
    }
}

/// Parsed argument for `atomcode plugin install/uninstall`.
/// Supports both `plugin@marketplace` (fully qualified) and bare
/// `plugin` (resolved across all marketplaces).
enum PluginSpec {
    /// Explicit `plugin@marketplace` — use as-is.
    Qualified { plugin: String, marketplace: String },
    /// Bare plugin name — needs marketplace resolution.
    Bare { plugin: String },
}

/// Parse a plugin spec string. Accepts both `plugin@marketplace` and
/// bare `plugin` (resolved across all registered marketplaces).
fn parse_plugin_spec(s: &str) -> Result<PluginSpec> {
    let s = s.trim();
    if s.is_empty() {
        anyhow::bail!(t(Msg::CliExpectedPluginPluginMarketplaceGotEmpty));
    }
    if let Some((plugin, mp)) = s.split_once('@') {
        if plugin.trim().is_empty() || mp.trim().is_empty() {
            anyhow::bail!(t(Msg::CliPluginMarketplaceNameNotEmpty {
                s: &s.to_string()
            }));
        }
        Ok(PluginSpec::Qualified {
            plugin: plugin.trim().to_string(),
            marketplace: mp.trim().to_string(),
        })
    } else {
        Ok(PluginSpec::Bare {
            plugin: s.to_string(),
        })
    }
}

/// CLI (non-TUI) upgrade driver — prints progress to stdout and
/// success/error messages the same way `install.sh` does.
async fn run_upgrade_cli(force: bool) -> Result<()> {
    use atomcode_updater::{self as self_update, UpgradeEvent, ALREADY_LATEST};

    let current = format!("v{}", env!("CARGO_PKG_VERSION"));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UpgradeEvent>();

    // Spawn the driver; consume events on the main task so stdout
    // writes don't interleave unpredictably with the upgrade work.
    let driver = tokio::spawn(self_update::run_upgrade(current.clone(), force, tx));

    use std::io::IsTerminal;
    let interactive = io::stdout().is_terminal();
    let mut meter = atomcode::upgrade_progress::DownloadMeter::default();
    let mut started = None;
    let mut progress_line = false;
    let mut ticks = tokio::time::interval(atomcode::upgrade_progress::REFRESH);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let next = tokio::select! {
            event = rx.recv() => event,
            _ = ticks.tick(), if interactive && started.is_some() => {
                if let Some(start) = started {
                    let frame = meter.frame(tokio::time::Instant::now() - start);
                    let width = crossterm::terminal::size().map(|size| size.0 as usize).unwrap_or(80).saturating_sub(5);
                    print!("\r\x1b[2K    {}", frame.download_line(width));
                    io::stdout().flush().ok();
                    progress_line = true;
                }
                continue;
            }
        };
        let Some(ev) = next else {
            break;
        };
        if !matches!(&ev, UpgradeEvent::Downloading { .. }) {
            started = None;
            if progress_line {
                print!("\r\x1b[2K");
                io::stdout().flush().ok();
                progress_line = false;
            }
        }
        match ev {
            UpgradeEvent::ManifestFetched { version } => {
                println!("{}", t(Msg::CliLatestVersion { version: &version }));
            }
            UpgradeEvent::Downloading { bytes, total } => {
                if started.is_none() {
                    started = Some(tokio::time::Instant::now());
                    if !interactive {
                        println!("{}", t(Msg::CliDownloadingUpdate));
                    }
                }
                meter.update(bytes, total);
            }
            UpgradeEvent::Verifying => {
                println!("{}", t(Msg::CliVerifying));
            }
            UpgradeEvent::Replacing => {
                println!("{}", t(Msg::CliReplacingBinary));
            }
            UpgradeEvent::Done {
                version,
                backup,
                exe: _,
            } => {
                println!(
                    "{}",
                    t(Msg::CliUpgradedPreviousVersionKept {
                        version: &version.to_string(),
                        backup: &backup.display().to_string()
                    })
                );
                println!("{}", t(Msg::CliRunAtomcodeStartNewVersion));
            }
            // CLI path never spawns a rollback via this channel and the
            // driver below translates errors into the returned Result
            // (not a Failed event) — these arms exist only to keep the
            // match exhaustive if the TUI path ever reuses this code.
            UpgradeEvent::Failed(msg) => {
                eprintln!(
                    "{}",
                    t(Msg::CliUpgradeFailed {
                        msg: &msg.to_string()
                    })
                );
            }
            UpgradeEvent::RolledBack { exe, backup, .. } => {
                println!(
                    "{}",
                    t(Msg::CliRolledBackExeBackup {
                        exe: &exe.display().to_string(),
                        backup: &backup.display().to_string()
                    })
                );
            }
        }
    }

    if progress_line {
        print!("\r\x1b[2K");
        io::stdout().flush().ok();
    }
    match driver.await {
        Ok(Ok(summary)) => {
            if let Some(note) = atomcode_updater::upgrade_note(&summary.updates) {
                println!("  {note}");
            }
            Ok(())
        }
        Ok(Err(e)) => {
            if let Some(message) = atomcode::tui_upgrade::manifest_connection_message(&e) {
                return Err(anyhow::Error::msg(message));
            }
            let msg = format!("{:#}", e);
            if msg.contains(ALREADY_LATEST) {
                // Friendly path — not an error, just "nothing to do".
                println!("  {}", msg.replace(&format!("{}: ", ALREADY_LATEST), ""));
                Ok(())
            } else {
                Err(e)
            }
        }
        Err(e) => Err(anyhow::anyhow!(t(Msg::CliUpgradeTaskPanicked {
            error: &e.to_string()
        }))),
    }
}

fn run_rollback_cli() -> Result<()> {
    // With the pause: a bare swap is undone by the next launch's auto-update.
    let summary = atomcode_updater::rollback_and_pause()?;
    println!(
        "{}",
        t(Msg::CliRolledBackPreviousBinaryNowOther {
            exe: &summary.exe.display().to_string(),
            backup: &summary.backup.display().to_string()
        })
    );
    for note in atomcode_updater::rollback_notes(&summary.updates) {
        println!("  {note}");
    }
    println!("{}", t(Msg::CliRunAtomcodeStartRolledBackVersion));
    Ok(())
}

/// Core CodingPlan flow shared by CLI-exit and CLI→TUI paths. Loads
/// the config (or starts from defaults if missing), runs the shared
/// `coding_plan::setup` orchestrator, persists the config on success,
/// and returns the rendered human-readable report — the caller decides
/// whether to print it to stdout or stash it for the TUI to surface.
fn run_codingplan_core(
    path: &std::path::Path,
    telemetry: Option<&std::sync::Arc<atomcode_telemetry::Telemetry>>,
    require_setup: bool,
) -> Result<String> {
    // Missing config is legitimate on first install — start from defaults
    // so the flow can still add AtomGit providers to a fresh config.toml.
    let mut config = match Config::load(path) {
        Ok(c) => c,
        Err(e) if require_setup && path.try_exists()? => return Err(e),
        Err(_) => Config::default(),
    };
    if require_setup {
        atomcode_config::config::offline::seed_offline_from_config(Some(&config));
        if atomcode_config::config::offline::is_offline_active() {
            anyhow::bail!(t(Msg::CliCodingplanSignRequiresNetworkAccess));
        }
    }
    atomcode_config::proxy::apply_process_proxy_config(&config.network.proxy);
    atomcode_config::proxy::set_model_proxy(&config.network.model_proxy);

    // If the stored token is locally valid (file present, expires_in
    // not yet past) but the server rejects it (revoked, refresh-token
    // dead, etc.), the orchestrator sets `report.auth_expired = true`.
    // Run OAuth *once* on that path — same flow `atomcode login` would
    // use — then re-run setup against the fresh token. Without this
    // the user sees the report ending in "claim failed — run `atomcode
    // login` again" and has to do manually what `codingplan` could
    // do itself.
    let mut report = atomcode_codingplan::run(
        &mut config,
        atomcode_coding::config::product_dirs_from_env().user(),
        telemetry,
        atomcode_codingplan::DefaultModelPolicy::AdoptServerDefault,
    )?;
    if report.auth_expired {
        use atomcode_config::i18n::{t, Msg};
        print!("{}", t(Msg::CpReauthAfter401));
        match atomcode_auth::login(
            atomcode_coding::config::product_dirs_from_env().user(),
            telemetry,
        )
        .and_then(|auth| {
            atomcode_auth::save_auth(
                atomcode_coding::config::product_dirs_from_env().user(),
                &auth,
            )
            .map(|_| auth)
        }) {
            Ok(_) => {
                report = atomcode_codingplan::run(
                    &mut config,
                    atomcode_coding::config::product_dirs_from_env().user(),
                    telemetry,
                    atomcode_codingplan::DefaultModelPolicy::AdoptServerDefault,
                )?;
            }
            Err(e) => {
                // Re-OAuth itself failed (user pressed Ctrl+C, network
                // dead, etc.). Print the *original* report so users
                // still see what triggered the retry, then bail.
                println!("{}", report.render());
                anyhow::bail!(t(Msg::CliReAuthenticationFailed {
                    error: &format!("{:#}", e)
                }));
            }
        }
    }

    let should_persist = report.should_persist_config();
    if require_setup && !should_persist {
        anyhow::bail!(t(Msg::CliCodingplanSignModelSetupFailed));
    }
    if should_persist {
        let persisted = match atomcode_config::ConfigStore::new(path).update(|latest| {
            atomcode_codingplan::merge_successful_config(
                latest,
                &config,
                &report,
                atomcode_codingplan::DefaultModelPolicy::AdoptServerDefault,
            )
        }) {
            Ok(_) => true,
            Err(e) if require_setup => return Err(e.into()),
            Err(e) => {
                eprintln!(
                    "{}",
                    t(Msg::CliFailedSaveConfig {
                        path: &path.display().to_string(),
                        error: &format!("{:#}", e)
                    })
                );
                false
            }
        };
        // Stamp the sync marker alongside the config write. The drift
        // monitor on the TUI side reads this to decide whether to warn
        // about stale provider lists (> 24h + server drift). A failed
        // marker write is non-fatal — the config already landed; only
        // the 24h hint would be miscounted, which self-corrects on the
        // next successful run.
        if persisted {
            if let Err(e) = atomcode_codingplan::write_last_sync_now(
                atomcode_coding::config::product_dirs_from_env().user(),
            ) {
                tracing::debug!(error = %format!("{e:#}"), "could not note when the models were synced");
            }
        }
    }

    Ok(report.render())
}

/// Guard so the two-link panic-hook chain (pre-telemetry hook + telemetry-aware
/// hook that chains to it) writes the crash log exactly once.
static CRASH_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Synchronously append a panic's location + message + backtrace to
/// `$ATOMCODE_HOME/logs/panic.log`, then `flush` + `sync_all` so the bytes are
/// durable **before** the hook returns and the runtime calls `abort()`
/// (`panic = "abort"` in the release profile).
///
/// Why this exists: with `abort`, neither of the existing report paths
/// survives a crash — stderr is lost when the terminal window closes (Windows
/// resize crash), and `Telemetry::track` is async (mpsc → background tokio
/// writer), so abort kills the writer mid-segment and the `.partial` queue file
/// is discarded. A blocking, fsync'd file write is the only sink that survives.
/// Best-effort: every step swallows errors so the hook never re-panics.
fn write_crash_log(info: &std::panic::PanicHookInfo<'_>) {
    use std::io::Write;
    use std::sync::atomic::Ordering;
    if CRASH_LOGGED.swap(true, Ordering::SeqCst) {
        return;
    }
    // Same `logs/` dir as [`atomcode_log_path`], so it must resolve the same
    // way: that one goes through `Config::config_dir()`, this one used to hard-
    // code `~/.atomcode`, and with `$ATOMCODE_HOME` set the two split into
    // different trees — `atomcode.log` where the user configured it, the crash
    // report somewhere they never look.
    //
    // This also drops the old give-up-if-no-home arm: with nothing resolvable
    // the report now lands in a cwd-relative dir, matching every other path the
    // process writes, rather than being silently discarded.
    let dir = atomcode_config::config::Config::config_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("panic.log"))
    else {
        return;
    };
    let loc = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "unknown".into());
    let msg = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_default();
    let thread = std::thread::current()
        .name()
        .unwrap_or("unknown")
        .to_string();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // `force_capture` ignores RUST_BACKTRACE and always resolves frames.
    let bt = std::backtrace::Backtrace::force_capture();
    let _ = writeln!(f, "\n==== AtomCode panic @ unix:{ts} thread:{thread} ====");
    let _ = writeln!(f, "location: {loc}");
    let _ = writeln!(f, "message : {msg}");
    let _ = writeln!(f, "backtrace:\n{bt}");
    let _ = f.flush();
    let _ = f.sync_all();
}

/// Install the telemetry-aware panic hook. Replaces the minimal pre-init hook
/// set in `main()` so panics are both reported cleanly to the terminal AND
/// sent as a `Panic` telemetry event before the process exits.
fn install_panic_hook(telemetry: std::sync::Arc<atomcode_telemetry::Telemetry>) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Durable crash log FIRST — before restore_terminal / async telemetry /
        // abort, any of which can lose the panic on Windows (see write_crash_log).
        write_crash_log(info);
        restore_terminal_if_tui();
        let home = atomcode_config::util::real_home_dir();
        let cwd = std::env::current_dir().ok();
        let loc = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown".into());
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let scrubbed_loc =
            atomcode_telemetry::scrub::scrub_path(&loc, home.as_deref(), cwd.as_deref());
        let scrubbed_msg =
            atomcode_telemetry::scrub::message_head(&msg, home.as_deref(), cwd.as_deref());
        let frames =
            atomcode_telemetry::scrub::backtrace_top_k(&bt, 5, home.as_deref(), cwd.as_deref());
        telemetry.track(atomcode_telemetry::Event::Panic {
            location: scrubbed_loc,
            message_head: scrubbed_msg,
            thread: std::thread::current().name().unwrap_or("unknown").into(),
            backtrace_top_5: frames,
            error_kind: Some("panic".to_string()),
            error_data: Some(
                serde_json::json!({
                    "session_duration_secs": telemetry.uptime().as_secs() as u32,
                    "turns_completed": null,
                    "last_tool_name": null,
                    "last_event": null,
                })
                .to_string(),
            ),
        });
        default_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    /// Every command and flag that has help has it in the language in use. The
    /// doc comments are the English, so one written in Chinese is caught too.
    #[test]
    fn help_is_in_the_language_in_use() {
        use clap::CommandFactory;
        type Said<'a> = [Option<&'a clap::builder::StyledStr>; 2];
        fn walk(cmd: &clap::Command, path: &str, found: &mut Vec<(String, String)>) {
            fn add(path: &str, said: Said, found: &mut Vec<(String, String)>) {
                let said = said.into_iter().flatten();
                found.extend(said.map(|said| (path.to_owned(), said.to_string())));
            }
            for arg in cmd.get_arguments().filter(|arg| !arg.is_hide_set()) {
                let said = [arg.get_help(), arg.get_long_help()];
                add(&super::help_path(path, arg), said, found);
            }
            for sub in cmd.get_subcommands().filter(|sub| !sub.is_hide_set()) {
                let path = format!("{path} {}", sub.get_name());
                let path = path.trim_start();
                add(path, [sub.get_about(), sub.get_long_about()], found);
                walk(sub, path, found);
            }
        }
        let chinese = |text: &str| text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
        // These test binaries run in Chinese; the English is the definitions.
        let _guard = atomcode_i18n::test_lock();
        for (command, zh) in [
            (super::build_i18n_command(), true),
            (super::Cli::command(), false),
        ] {
            let mut found = Vec::new();
            walk(&command, "", &mut found);
            assert!(found.len() > 200, "only {} texts", found.len());
            assert!(
                !found.iter().any(|(_, text)| text.contains("{dir}")),
                "the directory's name is filled in"
            );
            found.retain(|(_, text)| chinese(text) != zh);
            assert!(found.is_empty(), "Chinese expected: {zh}: {found:#?}");
        }
    }

    /// clap's own words — headings, notes in brackets, complaints about an
    /// argument — are Chinese as well when the interface is.
    ///
    /// They are replaced in the rendered text, so a clap release that words
    /// something differently brings the English back; this is where it shows.
    #[test]
    fn clap_speaks_chinese_too() {
        fn paths(cmd: &clap::Command, at: &[String], found: &mut Vec<Vec<String>>) {
            found.push(at.to_vec());
            for sub in cmd.get_subcommands().filter(|sub| !sub.is_hide_set()) {
                let mut at = at.to_vec();
                at.push(sub.get_name().to_owned());
                paths(sub, &at, found);
            }
        }
        let said = |args: &[String]| {
            let all = std::iter::once("atomcode".to_owned()).chain(args.iter().cloned());
            let error = super::build_i18n_command()
                .try_get_matches_from(all)
                .expect_err("clap has something to say");
            atomcode_i18n::cli_chrome::zh(&error.render().to_string())
        };
        let _guard = atomcode_i18n::test_lock();
        let mut commands = Vec::new();
        paths(&super::build_i18n_command(), &[], &mut commands);
        assert!(commands.len() > 40, "only {} commands", commands.len());
        for mut args in commands {
            for flag in ["-h", "--help"] {
                args.push(flag.to_owned());
                let page = said(&args);
                for english in [
                    "Usage:",
                    "Commands:",
                    "Arguments:",
                    "Options:",
                    "ossible values:",
                    "[default:",
                    "[aliases:",
                    "[OPTIONS]",
                    "COMMAND]",
                    "Print ",
                ] {
                    assert!(!page.contains(english), "{args:?}: {english}\n{page}");
                }
                args.pop();
            }
        }
        for (wrong, expected) in [
            ("--resme", "无法识别的参数「--resme」"),
            ("mcp ad", "没有「ad」这个命令"),
            ("mcp add", "缺少以下必需的参数："),
            (
                "--festive nope",
                "「nope」不能用作「--festive <HOLIDAY>」的值",
            ),
            ("--prompt", "「--prompt <PROMPT>」需要一个值"),
            ("completion bash more", "无法识别的参数「more」"),
        ] {
            let args: Vec<String> = wrong.split(' ').map(str::to_owned).collect();
            let said = said(&args);
            assert!(said.starts_with(&format!("错误：{expected}")), "{said}");
            for english in [
                "error:", "tip:", "similar", "Usage:", "possible", "For more",
            ] {
                assert!(!said.contains(english), "{wrong}: {english}\n{said}");
            }
        }
    }

    /// The option table in `worker_threads` is in step with the real parser.
    ///
    /// An option added to the parser and forgotten in the table would let its
    /// value be read as the subcommand: `atomcode --resume daemon` would be
    /// taken for the server, and the terminal would keep the whole machine
    /// instead of its share. The table is a hand-written copy of what clap
    /// knows, so this is what keeps the copy honest.
    #[test]
    fn the_worker_option_table_matches_the_parser() {
        use clap::CommandFactory;
        let command = super::Cli::command();
        let listed = atomcode::worker_threads::options_with_separate_value();
        let mut missing: Vec<String> = Vec::new();
        let mut seen = 0usize;
        for argument in command.get_arguments() {
            // Whether it takes a value is asked of the **action**: an argument
            // that takes one is a `Set`, a flag is `SetTrue`/`Count`/`Help`.
            // Asking `get_num_args()` instead would answer `None` for every
            // derive-generated argument — the guard would then find nothing to
            // check and pass without looking at anything.
            if !argument.get_action().takes_values() {
                continue;
            }
            seen += 1;
            // **Every** option that takes a value needs an entry: clap accepts
            // both `--opt value` and `--opt=value`, and only the separated form
            // can be mistaken for the subcommand. So an option missing from the
            // table is a gap — not a proxy to be excused.
            //
            // The table spells options the way a person types them (`--resume`,
            // `-p`); clap names them without the dashes. Both sides are put in
            // the same shape before they are compared.
            let long = argument.get_long().map(|long| format!("--{long}"));
            let short = argument.get_short().map(|short| format!("-{short}"));
            let named = long
                .as_ref()
                .is_none_or(|long| listed.contains(&long.as_str()))
                && short
                    .as_ref()
                    .is_none_or(|short| listed.contains(&short.as_str()));
            if !named {
                missing.push(long.unwrap_or_else(|| short.unwrap_or_default()));
            }
        }
        assert!(
            seen > 0,
            "the guard must look at the options that take values, not at none of them"
        );
        assert!(
            missing.is_empty(),
            "these options take a value but are not in the table: {missing:?}"
        );
    }

    /// The option table has no **stale** entries.
    ///
    /// The other guard catches an option the parser has and the table does not.
    /// This one catches the opposite: an entry left in the table after the
    /// option was renamed or removed. A stale entry is harmless to the parser
    /// but lies to the reader — it says an option whose value is not there any
    /// more can be mistaken for the subcommand.
    #[test]
    fn the_worker_option_table_has_no_stale_entries() {
        use clap::CommandFactory;
        let command = super::Cli::command();
        let listed = atomcode::worker_threads::options_with_separate_value();
        // Every option the parser knows, in the shape the table spells them.
        let mut known: Vec<String> = Vec::new();
        for argument in command.get_arguments() {
            if let Some(long) = argument.get_long() {
                known.push(format!("--{long}"));
            }
            if let Some(short) = argument.get_short() {
                known.push(format!("-{short}"));
            }
        }
        let stale: Vec<&str> = listed
            .iter()
            .copied()
            .filter(|option| !known.iter().any(|known| known == option))
            .collect();
        assert!(
            !known.is_empty(),
            "the guard must know the parser's options, not none of them"
        );
        assert!(
            stale.is_empty(),
            "these entries are in the table but not in the parser: {stale:?}"
        );
    }

    /// `acp` is typed into other programs' settings, so a person has to be able
    /// to find it; the helpers AtomCode starts for itself stay out of sight.
    #[test]
    fn acp_is_listed_and_the_internal_helpers_are_not() {
        let help = <super::Cli as clap::CommandFactory>::command()
            .render_help()
            .to_string();
        assert!(
            help.lines()
                .any(|line| line.split_whitespace().next() == Some("acp")),
            "{help}"
        );
        assert!(!help.contains("__acp-login"), "{help}");
        assert!(!help.contains("__askpass"), "{help}");
    }

    /// What each subcommand is, for the worker count.
    ///
    /// The classification decides two things at once — whether the cores are
    /// shared, and whether the process table is read at all — and the two ways
    /// of being wrong are not symmetric. Calling a local command an agent costs
    /// a probe and a share it cannot use. Calling an agent command local gives
    /// it the floor instead of its share: it still runs, on two threads, and
    /// nothing tells anyone why. So the commands that look local but run an
    /// agent are pinned here, through the real parser.
    #[test]
    fn only_a_command_that_runs_no_agent_is_a_local_command() {
        use super::workload_of;
        use atomcode::worker_threads::Workload;
        let workload = |args: &[&str]| {
            use clap::Parser;
            let parsed =
                super::Cli::try_parse_from(std::iter::once("atomcode").chain(args.iter().copied()))
                    .unwrap_or_else(|error| panic!("{args:?} must parse: {error}"));
            workload_of(parsed.command.as_ref())
        };
        // A scheduled task is one turn, reached from the scheduler instead of
        // from the keyboard.
        assert_eq!(workload(&["schedule", "run", "task-1"]), Workload::Agent);
        assert_eq!(workload(&["schedule", "list"]), Workload::Local);
        // The one-shot review drives an agent, and `login` ends by opening the
        // screen.
        assert_eq!(workload(&["review"]), Workload::Agent);
        assert_eq!(workload(&["login"]), Workload::Agent);
        // A resumed session is a turn too — including one *named* like a local
        // command, and one whose prompt reads like a subcommand.
        assert_eq!(workload(&["resume", "status"]), Workload::Agent);
        assert_eq!(workload(&["--resume", "daemon"]), Workload::Agent);
        assert_eq!(workload(&["-p", "webui"]), Workload::Agent);
        // The screen, and the three servers.
        assert_eq!(workload(&[]), Workload::Agent);
        assert_eq!(workload(&["daemon"]), Workload::Server);
        assert_eq!(workload(&["webui"]), Workload::Server);
        assert_eq!(workload(&["acp"]), Workload::Server);
        // These answer and exit without a turn.
        for local in [
            &["status"][..],
            &["logout"][..],
            &["browser", "status"][..],
            &["git-auth", "status"][..],
            &["telemetry", "status"][..],
            &["hooks", "list"][..],
            &["import"][..],
            &["upgrade"][..],
            &["rollback"][..],
        ] {
            assert_eq!(
                workload(local),
                Workload::Local,
                "{local:?} runs no agent, so it takes no share"
            );
        }
    }

    #[test]
    fn no_review_is_available_without_disabling_tools_or_interactivity() {
        use clap::Parser;
        let cli = super::Cli::try_parse_from(["atomcode", "--no-review"]).unwrap();
        assert!(cli.no_review);
        assert!(!cli.no_tools);
        let headless =
            super::Cli::try_parse_from(["atomcode", "--no-review", "-p", "fix it"]).unwrap();
        assert!(headless.no_review);
        assert!(!headless.no_tools);
    }

    #[test]
    fn a_holiday_is_previewed_by_a_name_it_has() {
        for name in ["newyear", "spring"] {
            let cli = Cli::try_parse_from(["atomcode", "--festive", name]).unwrap();
            assert_eq!(cli.festive.as_deref(), Some(name));
        }
        assert!(Cli::try_parse_from(["atomcode", "--festive", "christmas"]).is_err());
    }

    #[test]
    fn powershell_headless_authorization_is_not_inherited_from_bash() {
        for tool in ["pwsh", "pwsh_start"] {
            assert!(!super::headless_auto_approve(false, false, tool));
            assert!(super::headless_auto_approve(false, true, tool));
            assert!(!super::headless_auto_approve(true, true, tool));
        }
        assert!(super::headless_auto_approve(false, false, "bash"));
        assert!(super::headless_auto_approve(false, false, "bash_start"));
    }

    #[test]
    fn lsp_probe_cli_has_bounded_read_only_methods_and_complete_positions() {
        assert!(Cli::try_parse_from([
            "atomcode",
            "lsp",
            "probe",
            "--file",
            "src/main.cj",
            "--method",
            "definition",
            "--line",
            "13",
            "--col",
            "26",
            "--trace",
            "verbose"
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "atomcode",
            "lsp",
            "probe",
            "--file",
            "src/main.cj",
            "--method",
            "rename",
            "--line",
            "13",
            "--col",
            "26"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "atomcode",
            "lsp",
            "probe",
            "--file",
            "src/main.cj",
            "--method",
            "hover"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "atomcode",
            "lsp",
            "probe",
            "--file",
            "src/main.cj",
            "--no-lsp-init-options"
        ])
        .is_ok());
    }

    #[test]
    fn explicit_missing_config_is_rejected_but_a_missing_default_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.toml");
        let error = super::prepare_config_file(&path, true, None).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("找不到配置文件：{}", path.display())
        );
        super::prepare_config_file(&path, false, None).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn an_explicit_config_can_be_seeded_before_validation() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("seed.toml");
        let source = "default_provider = \"test\"\n[providers.test]\ntype = \"openai\"\nbase_url = \"http://localhost/v1\"\nmodel = \"test\"\n";
        std::fs::write(&seed, source).unwrap();
        let target = dir.path().join("nested/config.toml");
        super::prepare_config_file(&target, true, Some(&seed)).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), source);
        assert_eq!(
            super::Config::load(&target).unwrap().default_provider,
            "test"
        );
        std::fs::write(&target, "broken = [").unwrap();
        super::prepare_config_file(&target, true, Some(&seed)).unwrap();
        assert!(super::Config::load_with_diagnostics(&target).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "broken = [");
    }

    #[cfg(unix)]
    #[test]
    fn config_inspection_failure_keeps_the_path_and_os_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("loop");
        std::os::unix::fs::symlink("loop", &path).unwrap();
        let error = super::prepare_config_file(&path, true, None).unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
        assert!(error.to_string().contains("无法检查"));
        assert!(error
            .chain()
            .last()
            .unwrap()
            .downcast_ref::<std::io::Error>()
            .is_some());
        assert!(!error.to_string().contains("not found"));
    }

    /// 现场(2026-10-09):`{:#}` 把同一句 Permission denied 打了三遍——每一层
    /// 既把下一层写进自己的话里,又把它交给 `source()`。说过的不再说;是会话
    /// 存储写不进去时,再告诉人数据目录可以换到哪儿。
    #[test]
    fn a_failure_is_reported_once_with_where_the_data_could_live_instead() {
        use atomcode_capabilities::session::SessionStoreError;
        // The raw code that means "permission denied" on this host: errno 13 on unix,
        // access-denied (5) on Windows. Read as a plain number, errno 13 is *not*
        // `PermissionDenied` there, so the advice below would never be offered and the
        // test would assert the opposite of what it means.
        let denied_code = if cfg!(windows) { 5 } else { 13 };
        let denied = SessionStoreError::Io {
            path: "/root/.x/sessions/47acaa0a9d16febb".into(),
            source: std::io::Error::from_raw_os_error(denied_code),
        };
        let middle = std::io::Error::new(std::io::ErrorKind::PermissionDenied, denied);
        let error = anyhow::Error::new(middle).context("coding runtime prepare failed");
        let said = super::error_report(&error);
        assert_eq!(
            said.matches(&format!("os error {denied_code}")).count(),
            1,
            "said once: {said}"
        );
        assert!(
            said.contains(&super::set_env_command(
                atomcode_config::distribution::HOME_ENV
            )),
            "{said}"
        );

        // A refusal that has nothing to do with the data directory is not met
        // with advice to move it (评审指出).
        let elsewhere = anyhow::Error::new(std::io::Error::from_raw_os_error(denied_code))
            .context("reading ./src/main.rs");
        let said = super::error_report(&elsewhere);
        assert!(
            !said.contains(atomcode_config::distribution::HOME_ENV),
            "{said}"
        );
    }

    /// The command is one the person's shell can run: `export` is not a
    /// PowerShell word (评审指出).
    #[test]
    fn the_command_to_move_the_data_is_the_platforms_own() {
        let said = super::set_env_command("ATOMCODE_HOME");
        if cfg!(windows) {
            assert!(said.starts_with("$env:ATOMCODE_HOME"), "{said}");
        } else {
            assert!(said.starts_with("export ATOMCODE_HOME="), "{said}");
        }
    }

    /// `[ui] theme` reaches the row-assembled screen; `--theme` overrides it
    /// for one launch, and `auto` leaves the terminal to be asked.
    #[test]
    fn the_configured_theme_reaches_the_screen_unless_the_flag_overrides_it() {
        use atomcode_config::config::UiTheme;
        assert_eq!(
            super::screen_theme(None, UiTheme::Light).as_deref(),
            Some("light")
        );
        assert_eq!(
            super::screen_theme(None, UiTheme::Dark).as_deref(),
            Some("dark")
        );
        assert_eq!(super::screen_theme(None, UiTheme::Auto), None);
        assert_eq!(
            super::screen_theme(Some("dark"), UiTheme::Light).as_deref(),
            Some("dark")
        );
    }

    /// `hooks list/paths` shows what reading each file came to, not just whether it
    /// exists: a file that does not parse used to show ✓ beside "(No hooks loaded)".
    #[test]
    fn a_hooks_file_line_says_whether_its_hooks_run() {
        use atomcode_capabilities::cc_hooks::HooksFileStatus;
        let path = std::path::Path::new("/w/.hooks.json");
        let line = |status| super::hooks_file_line("项目：", path, &status);
        assert_eq!(
            line(HooksFileStatus::Missing),
            "  ✗ 项目： /w/.hooks.json  （未找到）"
        );
        let broken = line(HooksFileStatus::Malformed {
            error: "expected value at line 2 column 3".into(),
        });
        assert!(broken.starts_with("  ⚠ 项目："), "{broken}");
        assert!(broken.contains("line 2 column 3") && broken.contains("都不会运行"));
        assert_eq!(
            line(HooksFileStatus::Loaded {
                hooks: 3,
                disabled: 1,
                unknown_events: Vec::new()
            }),
            "  ✓ 项目： /w/.hooks.json  （3 个 hook，停用 1 个）"
        );
        let skipped = line(HooksFileStatus::Loaded {
            hooks: 1,
            disabled: 0,
            unknown_events: vec!["OnUserPromptSubmit".into()],
        });
        assert!(skipped.starts_with("  ⚠ 项目："), "{skipped}");
        assert!(skipped.contains("1 个 hook；") && skipped.contains("\"OnUserPromptSubmit\""));
    }
    use super::{
        apply_cli_runtime_overrides, atomcode_log_path, close_thinking_chunk, fold_resume_headless,
        format_thinking_chunk, format_verbose_tool_chunk, headless_completion_exit_code,
        headless_completion_notify_reason, headless_denial_exit_code, hook_status_notices,
        interactive_provider_bootstrap, is_completion_invocation, launch_warnings,
        merge_startup_notices, print_shell_completion, resolve_in_catalog, resolve_working_dir,
        resume_candidates, resume_hint_line, runtime_config_from, should_fork_busy_continue,
        startup_notices, truncate_log_line, Cli, Commands, HeadlessOutputFormat, ToolAccess,
        DEFAULT_LOG_DIRECTIVES,
    };
    use clap::Parser;

    #[test]
    fn headless_follow_up_is_a_literal_user_preset() {
        let cli = Cli::try_parse_from([
            "atomcode",
            "-p",
            "original",
            "--follow-up",
            "Review once\n保留原文",
        ])
        .unwrap();
        assert_eq!(cli.follow_up.as_deref(), Some("Review once\n保留原文"));
        assert_eq!(cli.prompt.as_deref(), Some("original"));
    }

    #[test]
    fn headless_new_session_follow_up_rejects_ambiguous_modes() {
        let cli = Cli::try_parse_from([
            "atomcode",
            "-p",
            "task",
            "--follow-up-new-file",
            "next.json",
        ])
        .unwrap();
        assert_eq!(
            cli.follow_up_new_file.as_deref(),
            Some(std::path::Path::new("next.json"))
        );
        assert!(Cli::try_parse_from([
            "atomcode",
            "--follow-up",
            "same",
            "--follow-up-new-file",
            "next.json"
        ])
        .is_err());
    }

    #[test]
    fn coding_prompt_flags_preserve_bytes_and_reject_conflicts_or_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("persona.md");
        std::fs::write(&file, "文件原文\n  preserved\n").unwrap();
        let cli = Cli::try_parse_from([
            "atomcode",
            "--system-prompt-file",
            file.to_str().unwrap(),
            "--append-system-prompt",
            "APPEND",
        ])
        .unwrap();
        let resolved = super::resolve_prompt_overrides(&cli).unwrap();
        assert_eq!(resolved.replace.as_deref(), Some("文件原文\n  preserved\n"));
        assert_eq!(resolved.append.as_deref(), Some("APPEND"));
        assert!(Cli::try_parse_from([
            "atomcode",
            "--system-prompt",
            "x",
            "--system-prompt-file",
            "y"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "atomcode",
            "--append-system-prompt",
            "x",
            "--append-system-prompt-file",
            "y"
        ])
        .is_err());
        let cli = Cli::try_parse_from(["atomcode", "--system-prompt", "  "]).unwrap();
        assert!(super::resolve_prompt_overrides(&cli).is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(super::resolve_prompt_overrides(
            &Cli::try_parse_from(["atomcode", "--system-prompt-file", file.to_str().unwrap(),])
                .unwrap()
        )
        .is_err());
    }
    use clap_complete::Shell;
    use std::path::PathBuf;

    fn catalog_entry(
        id: &str,
        name: &str,
        updated_at_ms: i64,
    ) -> atomcode_capabilities::session::CatalogEntry {
        atomcode_capabilities::session::CatalogEntry {
            id: id.to_string(),
            name: name.to_string(),
            fork_root_id: None,
            project_bucket: "0123456789abcdef".to_string(),
            working_dir: PathBuf::from("/w"),
            created_at_ms: 0,
            updated_at_ms,
            message_count: 1,
            turn_count: 1,
            presence: atomcode_capabilities::session::CatalogPresence::NativeOnly,
            needs_newer_version: false,
            unindexed_conversation: false,
            origin: Default::default(),
        }
    }

    /// A fork the original has since moved past is hidden from the lists — and
    /// still resumable by the id its own exit hint printed. A name still lands
    /// on the newest member of the lineage.
    #[test]
    fn a_fork_hidden_by_its_lineage_is_still_found_by_its_id() {
        let root = catalog_entry("root", "读配置", 300);
        let mut fork = catalog_entry("fork", "读配置", 100);
        fork.fork_root_id = Some("root".into());
        let all = vec![root, fork];

        let by_id = resume_candidates(all.clone(), "fork");
        assert_eq!(resolve_in_catalog(&by_id, "fork").as_deref(), Some("fork"));

        let by_name = resume_candidates(all.clone(), "读配置");
        assert_eq!(
            resolve_in_catalog(&by_name, "读配置").as_deref(),
            Some("root")
        );

        // The collapse is what hid it: through it alone the id matches nothing.
        let mut collapsed = all;
        atomcode_capabilities::session::SessionManager::collapse_fork_lineages(&mut collapsed);
        assert_eq!(resolve_in_catalog(&collapsed, "fork"), None);
    }

    #[test]
    fn resolve_in_catalog_prefers_exact_id_then_most_recent_name() {
        let catalog = vec![
            catalog_entry("aaa", "review", 100),
            catalog_entry("bbb", "review", 300), // newer duplicate name
            catalog_entry("ccc", "deploy", 200),
        ];
        // Exact id wins even when a name also matches something.
        assert_eq!(resolve_in_catalog(&catalog, "ccc").as_deref(), Some("ccc"));
        // Ambiguous name resolves to the most-recently-updated session.
        assert_eq!(
            resolve_in_catalog(&catalog, "review").as_deref(),
            Some("bbb")
        );
        // Unique name.
        assert_eq!(
            resolve_in_catalog(&catalog, "deploy").as_deref(),
            Some("ccc")
        );
        // No match.
        assert_eq!(resolve_in_catalog(&catalog, "nope"), None);
        assert_eq!(resolve_in_catalog(&[], "review"), None);
    }

    #[test]
    fn resolve_resume_elsewhere_switches_to_the_sessions_own_existing_dir() {
        use super::{resolve_resume_elsewhere, ResumeElsewhere};
        let mut a = catalog_entry("aaa", "review", 100);
        a.working_dir = PathBuf::from("/proj/a");
        let mut b = catalog_entry("bbb", "deploy", 200);
        b.working_dir = PathBuf::from("/proj/b");
        let global = vec![a, b];
        // Exact id → adopt that session's own directory (which "exists").
        match resolve_resume_elsewhere(&global, "bbb", |_| true) {
            ResumeElsewhere::SwitchTo { id, dir } => {
                assert_eq!(id, "bbb");
                assert_eq!(dir, PathBuf::from("/proj/b"));
            }
            other => panic!("expected SwitchTo, got {other:?}"),
        }
    }

    #[test]
    fn resolve_resume_elsewhere_reports_missing_dir_without_switching() {
        use super::{resolve_resume_elsewhere, ResumeElsewhere};
        let mut a = catalog_entry("aaa", "review", 100);
        a.working_dir = PathBuf::from("/gone");
        // Found, but its directory no longer exists → DirMissing (caller errors,
        // does NOT silently switch to a dead path).
        match resolve_resume_elsewhere(&[a], "aaa", |_| false) {
            ResumeElsewhere::DirMissing { dir } => assert_eq!(dir, PathBuf::from("/gone")),
            other => panic!("expected DirMissing, got {other:?}"),
        }
    }

    #[test]
    fn resolve_resume_elsewhere_name_picks_most_recent_else_not_found() {
        use super::{resolve_resume_elsewhere, ResumeElsewhere};
        let mut a = catalog_entry("aaa", "review", 100);
        a.working_dir = PathBuf::from("/a");
        let mut b = catalog_entry("bbb", "review", 300); // newer duplicate name
        b.working_dir = PathBuf::from("/b");
        let global = vec![a, b];
        // Ambiguous name across projects → most-recently-updated session's dir.
        match resolve_resume_elsewhere(&global, "review", |_| true) {
            ResumeElsewhere::SwitchTo { id, dir } => {
                assert_eq!(id, "bbb");
                assert_eq!(dir, PathBuf::from("/b"));
            }
            other => panic!("expected SwitchTo, got {other:?}"),
        }
        // Nothing matches anywhere → NotFound (caller keeps the hard error).
        assert!(matches!(
            resolve_resume_elsewhere(&global, "nope", |_| true),
            ResumeElsewhere::NotFound
        ));
    }

    #[test]
    fn resume_hint_line_forms_match_headless_vs_tui_and_language() {
        // Headless continues a pipe run with `-p … --resume <id>`.
        assert_eq!(
            resume_hint_line("abc", true, false),
            "To resume this session, run: atomcode -p \"…\" --resume abc"
        );
        // TUI shows the `resume <id>` subcommand (codex parity).
        assert_eq!(
            resume_hint_line("abc", false, false),
            "To resume this session, run: atomcode resume abc"
        );
        // Chinese locale.
        assert_eq!(
            resume_hint_line("abc", false, true),
            "继续此会话，运行：atomcode resume abc"
        );
    }

    #[test]
    fn resume_flag_and_subcommand_parse() {
        // `-p "…" --resume <id>` → headless resume.
        let c = Cli::try_parse_from(["atomcode", "-p", "hi", "--resume", "sid"]).unwrap();
        assert_eq!(c.resume.as_deref(), Some("sid"));
        // `resume <id>` subcommand.
        let c = Cli::try_parse_from(["atomcode", "resume", "sid"]).unwrap();
        assert!(matches!(
            c.command,
            Some(Commands::Resume { session: Some(s), .. }) if s == "sid"
        ));
        // bare `resume` → most recent.
        let c = Cli::try_parse_from(["atomcode", "resume"]).unwrap();
        assert!(matches!(
            c.command,
            Some(Commands::Resume { session: None, .. })
        ));
        // `resume <id> -p "…"` → headless resume, same field `--resume` reads.
        let mut c = Cli::try_parse_from(["atomcode", "resume", "sid", "-p", "hi"]).unwrap();
        assert!(matches!(
            &c.command,
            Some(Commands::Resume { session: Some(s), prompt: Some(p), .. })
                if s == "sid" && p == "hi"
        ));
        fold_resume_headless(&mut c).unwrap();
        assert_eq!(c.prompt.as_deref(), Some("hi"));
        assert!(c.prompt_file.is_none());
        // … still headless when the prompt comes from a file.
        let mut c =
            Cli::try_parse_from(["atomcode", "resume", "sid", "--prompt-file", "p.txt"]).unwrap();
        fold_resume_headless(&mut c).unwrap();
        assert_eq!(
            c.prompt_file.as_deref(),
            Some(std::path::Path::new("p.txt"))
        );
        // No prompt → the TUI launch stays as it was.
        let mut c = Cli::try_parse_from(["atomcode", "resume", "sid"]).unwrap();
        fold_resume_headless(&mut c).unwrap();
        assert!(c.prompt.is_none());
        // `-p` and `--prompt-file` are exclusive within the subcommand too.
        assert!(Cli::try_parse_from([
            "atomcode",
            "resume",
            "sid",
            "-p",
            "hi",
            "--prompt-file",
            "p.txt"
        ])
        .is_err());
        // Two spellings of the headless prompt on one launch are refused.
        let mut c =
            Cli::try_parse_from(["atomcode", "-p", "a", "resume", "sid", "-p", "b"]).unwrap();
        assert!(fold_resume_headless(&mut c).is_err());
        // `--resume` conflicts with `--continue`.
        assert!(Cli::try_parse_from(["atomcode", "-p", "hi", "-c", "--resume", "x"]).is_err());
    }

    #[test]
    fn webui_distinguishes_an_omitted_port_from_an_explicit_port() {
        for (args, expected) in [
            (vec!["atomcode", "webui"], None),
            (vec!["atomcode", "webui", "--port", "13457"], Some(13457)),
            (vec!["atomcode", "webui", "--port", "0"], Some(0)),
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(matches!(cli.command, Some(Commands::Webui { port, .. }) if port == expected));
        }
    }

    #[test]
    fn webui_service_actions_are_exclusive() {
        let cli = Cli::try_parse_from(["atomcode", "webui", "--install-service"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Webui {
                install_service: true,
                ..
            })
        ));
        for args in [
            vec![
                "atomcode",
                "webui",
                "--install-service",
                "--uninstall-service",
            ],
            vec![
                "atomcode",
                "webui",
                "--uninstall-service",
                "--service-status",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn completion_subcommand_defaults_to_bash_and_accepts_all_supported_shells() {
        let default = Cli::try_parse_from(["atomcode", "completion"]).unwrap();
        assert!(matches!(
            default.command,
            Some(Commands::Completion(command)) if command.shell == Shell::Bash
        ));

        for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
            let parsed = Cli::try_parse_from(["atomcode", "completion", shell]).unwrap();
            assert!(matches!(parsed.command, Some(Commands::Completion(_))));
        }
    }

    #[test]
    fn headless_eval_flags_accept_inline_or_file_prompts() {
        let inline =
            Cli::try_parse_from(["atomcode", "-p", "answer", "--ephemeral", "--no-tools"]).unwrap();
        assert!(inline.ephemeral);
        assert!(inline.no_tools);

        let jsonl =
            Cli::try_parse_from(["atomcode", "-p", "answer", "--output-format", "jsonl"]).unwrap();
        assert_eq!(jsonl.output_format, HeadlessOutputFormat::Jsonl);

        let file =
            Cli::try_parse_from(["atomcode", "--prompt-file", "prompt.txt", "--no-tools"]).unwrap();
        assert!(file.no_tools);
    }

    #[test]
    fn headless_eval_flags_reject_interactive_and_resume_combinations() {
        assert!(Cli::try_parse_from(["atomcode", "--ephemeral"]).is_err());
        assert!(Cli::try_parse_from(["atomcode", "--no-tools"]).is_err());
        assert!(Cli::try_parse_from(["atomcode", "--output-format", "jsonl"]).is_err());
        assert!(Cli::try_parse_from(["atomcode", "-p", "answer", "-c", "--ephemeral"]).is_err());
    }

    #[test]
    fn read_only_is_headless_and_excludes_what_would_widen_it() {
        let cli = Cli::try_parse_from(["atomcode", "-p", "explain", "--read-only"]).unwrap();
        assert_eq!(
            ToolAccess::from_flags(cli.no_tools, cli.read_only),
            ToolAccess::ReadOnly
        );
        assert!(Cli::try_parse_from([
            "atomcode",
            "-p",
            "explain",
            "--read-only",
            "--resume",
            "id"
        ])
        .is_ok());
        for args in [
            &["--read-only"][..],
            &["-p", "x", "--read-only", "--no-tools"],
            &["-p", "x", "--read-only", "--dangerously-skip-permissions"],
            // It starts a session of its own, with permissions of its own.
            &["-p", "x", "--read-only", "--follow-up-new-file", "a.json"],
        ] {
            assert!(
                Cli::try_parse_from(["atomcode"].iter().chain(args)).is_err(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn denied_headless_turn_reports_the_process_exit_code_in_its_terminal() {
        assert_eq!(headless_denial_exit_code(0, true), 2);
        assert_eq!(headless_denial_exit_code(1, true), 1);
        assert_eq!(headless_denial_exit_code(0, false), 0);
    }

    #[test]
    fn completion_scripts_cover_all_supported_shells() {
        for shell in [
            Shell::Bash,
            Shell::Zsh,
            Shell::Fish,
            Shell::PowerShell,
            Shell::Elvish,
        ] {
            let mut output = Vec::new();
            print_shell_completion(shell, &mut output);
            let script = String::from_utf8(output).unwrap();
            assert!(!script.is_empty(), "{shell:?} script should not be empty");
            assert!(
                script.contains("atomcode"),
                "{shell:?} script should target atomcode"
            );
            assert!(
                script.contains("completion"),
                "{shell:?} script should include the completion command"
            );
            assert!(
                !script.contains("__askpass"),
                "{shell:?} script should not expose the internal askpass helper"
            );
            assert!(
                !script.contains("codingplan"),
                "{shell:?} script should not expose deprecated hidden aliases"
            );
            assert!(
                script.contains("acp"),
                "{shell:?} script should include the acp command"
            );
            assert!(
                !script.contains("__acp-login"),
                "{shell:?} script should not expose the internal acp login helper"
            );
        }
    }

    #[test]
    fn completion_early_exit_only_matches_the_root_subcommand() {
        let invocation =
            |args: &[&str]| is_completion_invocation(args.iter().map(std::ffi::OsString::from));

        assert!(invocation(&["completion", "zsh"]));
        assert!(invocation(&["--no-telemetry", "completion", "fish"]));
        assert!(invocation(&[
            "--config",
            "/tmp/config.toml",
            "completion",
            "bash"
        ]));
        assert!(!invocation(&["--provider", "completion"]));
        assert!(!invocation(&["-p", "completion"]));
        assert!(!invocation(&["mcp", "add", "completion", "server"]));
        assert!(!invocation(&["--", "completion"]));
    }

    #[test]
    fn log_path_is_logs_subdir_of_config_dir() {
        // The log lives at `<config_dir>/logs/atomcode.log`; ATOMCODE_HOME/sudo
        // resolution is `Config::config_dir()`'s job (covered by its own tests), so
        // this pins only the join rule.
        assert_eq!(
            atomcode_log_path(PathBuf::from("/Users/x/.atomcode")),
            PathBuf::from("/Users/x/.atomcode/logs/atomcode.log")
        );
    }

    #[test]
    fn default_log_directives_parse() {
        // A malformed default would silently disable ALL logging via the fallback
        // path in `init_file_logging`; pin that it is a valid EnvFilter directive.
        assert!(tracing_subscriber::EnvFilter::try_new(DEFAULT_LOG_DIRECTIVES).is_ok());
    }

    #[test]
    fn config_and_session_startup_notices_are_both_preserved() {
        assert_eq!(
            merge_startup_notices(
                Some("bad provider ignored".into()),
                Some("busy session forked".into())
            )
            .as_deref(),
            Some("bad provider ignored\nbusy session forked")
        );
    }

    /// 开场那一段里,四类话一句都不会掉,而这一趟的处境排在最后。
    ///
    /// 钉的是**合起来那一步**:上面那条判据只证明每一句自己写得对,而三条
    /// 启动提示上一次是在「写对了但没人合进去」这一步丢的。
    #[test]
    fn everything_a_launch_has_to_say_is_in_the_opening_and_the_warnings_come_last() {
        let said = startup_notices(
            Some("switched to /elsewhere".into()),
            Some("bad provider ignored".into()),
            Some("busy session forked".into()),
            vec!["running as root".into()],
        )
        .expect("something to say");
        for line in [
            "switched to /elsewhere",
            "bad provider ignored",
            "busy session forked",
            "running as root",
        ] {
            assert!(said.contains(line), "`{line}` 掉了:\n{said}");
        }
        assert!(
            said.lines().last() == Some("running as root"),
            "这一趟的处境排在最后:\n{said}"
        );
        // 平常的那一次没有开场白 —— 不是一个空行。
        assert_eq!(startup_notices(None, None, None, Vec::new()), None);
    }

    /// 启动时那几句「你现在的处境和默认不一样」,该说的时候说,不该说的时候
    /// 一句都不说。
    ///
    /// **两半都要钉,而后一半才是这条判据的意义。** 只钉「开了就说」的话,
    /// 把这个函数写成「永远都说」照样全绿 —— 而那样每一次普通启动都会顶着
    /// 四条警告开场,人两天之后就不再看它们,于是真的那一次也漏掉。
    #[test]
    fn hook_startup_notices_separate_authorization_from_incompatibility() {
        use atomcode_capabilities::plugin::{InstallScope, PluginHookTrust};
        let status = |plugin: &str, hash: &str, trusted| PluginHookTrust {
            plugin: plugin.into(),
            marketplace: "test".into(),
            scope: InstallScope::User,
            plugin_id: format!("{plugin}@test"),
            hook_count: 1,
            events: vec!["SessionStart".into()],
            hash: hash.into(),
            trusted,
        };
        let notices = hook_status_notices(&[
            status("pending", "digest", false),
            status("broken", "invalid:long-command-and-hash", false),
            status("ready", "digest", true),
        ]);
        assert_eq!(notices.len(), 2);
        assert!(notices[0].contains("/plugin"));
        assert!(notices[1].contains("atomcode hooks list"));
        assert!(notices.iter().all(|line| !line.contains("invalid:")
            && !line.contains("long-command")
            && !line.contains("broken")));
        assert!(hook_status_notices(&[status("ready", "digest", true)]).is_empty());
    }

    #[test]
    fn a_launch_says_how_it_differs_from_the_ordinary_one_and_otherwise_says_nothing() {
        assert!(
            launch_warnings(false, false, false, &[]).is_empty(),
            "平常的那一次,一句都不说"
        );

        let all = launch_warnings(true, true, true, &["a".into(), "b".into()]);
        assert_eq!(all.len(), 4, "四件事各一句:{all:?}");
        // 启动只显示数量和操作入口，插件详情留在列表里。
        let plugins = all.last().expect("four lines");
        assert!(
            plugins.contains('2') && plugins.contains("/plugin"),
            "{plugins}"
        );

        // 各说各的:只有一件成立时,另外三句不许跟着出来。
        assert_eq!(launch_warnings(true, false, false, &[]).len(), 1);
        assert_eq!(launch_warnings(false, true, false, &[]).len(), 1);
        assert_eq!(launch_warnings(false, false, true, &[]).len(), 1);
        assert_eq!(launch_warnings(false, false, false, &["a".into()]).len(), 1);
        // 而四句彼此不同 —— 都指向同一句话的话,人分不出发生了什么。
        let mut distinct = all.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), 4, "{all:?}");
    }

    #[test]
    fn busy_continue_forks_only_for_interactive_session_contention() {
        let busy = atomcode_capabilities::session::SessionStoreError::SessionInUse {
            id: "source".into(),
            path: PathBuf::from("/sessions/source.lease"),
        };
        let missing = atomcode_capabilities::session::SessionStoreError::NotFound {
            path: PathBuf::from("/sessions/source.meta"),
        };

        assert!(should_fork_busy_continue(true, &busy));
        assert!(!should_fork_busy_continue(false, &busy));
        assert!(!should_fork_busy_continue(true, &missing));
    }

    #[test]
    fn verbose_tool_chunk_strips_ephemeral_activity_marker() {
        assert_eq!(
            format_verbose_tool_chunk("\u{1e}review · 2 findings · read_file"),
            "[progress] review · 2 findings · read_file\n"
        );
    }

    #[test]
    fn internal_agent_errors_are_headless_failures() {
        let completion = atomcode_coding::TurnCompletion::Completed {
            turn_id: 1,
            reason: atomcode_kernel::event::StopReason::InternalError,
            snapshot: std::sync::Arc::new(atomcode_kernel::message::SessionSnapshot::new(
                Vec::new(),
            )),
            stats: Default::default(),
        };
        assert_eq!(headless_completion_exit_code(&completion, 0), 1);
        assert_eq!(
            headless_completion_notify_reason(&completion),
            atomcode_capabilities::notify::NotifyStopReason::Error
        );
    }

    #[test]
    fn a_turn_paused_by_a_rate_limit_is_a_headless_failure() {
        let completion = atomcode_coding::TurnCompletion::Completed {
            turn_id: 1,
            reason: atomcode_kernel::event::StopReason::RateLimited,
            snapshot: std::sync::Arc::new(atomcode_kernel::message::SessionSnapshot::new(
                Vec::new(),
            )),
            stats: Default::default(),
        };
        assert_eq!(headless_completion_exit_code(&completion, 0), 1);
    }

    #[test]
    fn snapshot_unavailable_is_headless_failure_even_when_reason_is_stopped() {
        let completion = atomcode_coding::TurnCompletion::SnapshotUnavailable {
            turn_id: 1,
            reason: atomcode_kernel::event::StopReason::Stopped,
            error: atomcode_coding::RuntimeSnapshotError {
                message: "snapshot failed".into(),
            },
            stats: Default::default(),
        };

        assert_eq!(headless_completion_exit_code(&completion, 0), 1);
        assert_eq!(
            headless_completion_notify_reason(&completion),
            atomcode_capabilities::notify::NotifyStopReason::Error
        );
    }

    #[test]
    fn runtime_config_honors_provider_override() {
        // Regression: engine-v2 headless `--provider X` was silently ignored —
        // runtime_config_from read `default_provider` directly instead of routing
        // through `active_provider`, so the runtime picked the config default
        // (e.g. an AtomGit gateway needing a signer this build lacks) and a
        // `--provider deepseek` run hit the wrong endpoint and failed.
        let toml_str = r#"
            default_provider = "gateway"

            [providers.gateway]
            type = "openai"
            model = "gw-model"
            base_url = "https://llm-api.atomgit.com/v1"

            [providers.direct]
            type = "openai"
            api_key = "sk-direct"
            model = "direct-model"
            base_url = "https://api.deepseek.com"
            reasoning_history = "exclude"
        "#;
        let config: atomcode_config::config::Config = toml::from_str(toml_str).unwrap();
        let wd = PathBuf::from("/tmp/x");

        // No override → the config default (gateway), no reasoning_history set.
        let def = runtime_config_from(&config, &wd, None, None, false, false);
        assert_eq!(def.base_url, "https://llm-api.atomgit.com/v1");
        assert_eq!(def.model, "gw-model");
        assert_eq!(def.provider_name, "gateway");
        assert_eq!(def.reasoning_history, None);

        // `--provider direct` → that provider's endpoint/model/key + its per-provider
        // reasoning_history override, NOT the default.
        let ov = runtime_config_from(&config, &wd, Some("direct"), None, false, false);
        assert_eq!(ov.base_url, "https://api.deepseek.com");
        assert_eq!(ov.model, "direct-model");
        assert_eq!(ov.provider_name, "direct");
        assert_eq!(ov.api_key, "sk-direct");
        assert_eq!(ov.reasoning_history.as_deref(), Some("exclude"));
    }

    #[test]
    fn interactive_restart_recovers_new_schema_provider() {
        let config: atomcode_config::config::Config = toml::from_str(
            r#"
                default_model = "taotoken/glm_for_coding"

                [provider_accounts.taotoken]
                provider = "openai"
                base_url = "https://example.test/v1"
                api_key = "test"

                [models."taotoken/glm_for_coding"]
                account = "taotoken"
                model = "glm_for_coding"
                context_window = 131072
            "#,
        )
        .unwrap();
        let runtime_cfg = runtime_config_from(
            &config,
            std::path::Path::new("/tmp"),
            None,
            None,
            false,
            true,
        );

        assert!(config.providers.is_empty(), "legacy table stays empty");
        assert_eq!(
            interactive_provider_bootstrap(&runtime_cfg),
            atomcode_coding::ProviderBootstrap::RecoverAuthentication
        );
        let empty_runtime_cfg = runtime_config_from(
            &atomcode_config::config::Config::default(),
            std::path::Path::new("/tmp"),
            None,
            None,
            false,
            true,
        );
        assert_eq!(
            interactive_provider_bootstrap(&empty_runtime_cfg),
            atomcode_coding::ProviderBootstrap::Unavailable(
                atomcode_coding::ProviderUnavailableReason::NotConfigured
            )
        );
    }

    #[test]
    fn interactive_bootstrap_uses_runtime_fallback_resolution() {
        let config: atomcode_config::config::Config = toml::from_str(
            r#"
                default_model = "broken"

                [provider_accounts.missing]
                provider = "openai"

                [models.broken]
                account = "unknown"
                model = "broken-model"
                context_window = 131072

                [provider_accounts.usable]
                provider = "openai"
                base_url = "https://example.test/v1"
                api_key = "test"

                [models.usable]
                account = "usable"
                model = "fallback-model"
                context_window = 131072
            "#,
        )
        .unwrap();
        let runtime_cfg = runtime_config_from(
            &config,
            std::path::Path::new("/tmp"),
            None,
            None,
            false,
            true,
        );

        assert_eq!(runtime_cfg.model, "fallback-model");
        assert_eq!(
            interactive_provider_bootstrap(&runtime_cfg),
            atomcode_coding::ProviderBootstrap::RecoverAuthentication
        );
    }

    #[test]
    fn round_cap_checkpoint_default_off_and_propagates_to_agent_config() {
        // Guard against C1 regression: the interactive checkpoint is TUI-only,
        // opted in at the TUI spawn sites by flipping `round_cap_checkpoint` on
        // the runtime config. A direct test of the async CLI factory
        // (`spawn_native_cli_runtime`/`spawn_deferred_tui_runtime`) isn't
        // feasible here — both need a live runtime + provider bootstrap — so we
        // pin the propagation seam those sites rely on: the field defaults off
        // and `agent_config()` copies it through to the kernel-facing config.
        let toml_str = r#"
            default_provider = "p"
            [providers.p]
            type = "openai"
            model = "m"
            api_key = "k"
            base_url = "https://example.test/v1"
        "#;
        let config: atomcode_config::config::Config = toml::from_str(toml_str).unwrap();
        let wd = PathBuf::from("/tmp/x");

        // Default (headless / ACP / daemon behavior): checkpoint stays off.
        let mut cfg = runtime_config_from(&config, &wd, None, None, false, true);
        assert!(!cfg.round_cap_checkpoint, "defaults off");
        assert!(
            !cfg.agent_config().round_cap_checkpoint,
            "off config yields off agent"
        );

        // TUI opt-in: the flag flows through agent_config() to the kernel.
        cfg.round_cap_checkpoint = true;
        assert!(
            cfg.agent_config().round_cap_checkpoint,
            "TUI opt-in reaches the agent config"
        );
    }

    #[test]
    fn interactive_provider_override_becomes_the_in_process_default() {
        let mut config: atomcode_config::config::Config = toml::from_str(
            r#"
                default_provider = "gateway"

                [providers.gateway]
                type = "openai"
                model = "gw-model"

                [providers.direct]
                type = "openai"
                model = "direct-model"
            "#,
        )
        .unwrap();

        apply_cli_runtime_overrides(&mut config, Some("direct"), None).unwrap();

        assert_eq!(config.default_provider, "direct");
    }

    #[test]
    fn qualified_model_selection_switches_the_complete_provider_route() {
        let mut config: atomcode_config::config::Config = toml::from_str(
            r#"
                default_model = "deepseek/flash"

                [provider_accounts.deepseek]
                provider = "openai"
                base_url = "https://deepseek.example/v1"
                api_key = "deepseek-key"

                [models."deepseek/flash"]
                account = "deepseek"
                model = "deepseek-flash"
                context_window = 131072

                [provider_accounts.qianwenai]
                provider = "anthropic"
                base_url = "https://qianwen.example/v1"
                api_key = "qianwen-key"

                [models."qianwenai/qwen3.8-flash"]
                account = "qianwenai"
                model = "qwen3.8-flash"
                context_window = 131072
            "#,
        )
        .unwrap();

        apply_cli_runtime_overrides(&mut config, None, Some("qianwenai/qwen3.8-flash")).unwrap();

        assert_eq!(
            config.default_model.as_deref(),
            Some("qianwenai/qwen3.8-flash")
        );
        let runtime = runtime_config_from(
            &config,
            std::path::Path::new("/tmp"),
            None,
            None,
            false,
            false,
        );
        assert_eq!(runtime.provider_name, "qianwenai/qwen3.8-flash");
        assert_eq!(runtime.model, "qwen3.8-flash");
        assert_eq!(runtime.base_url, "https://qianwen.example/v1");
        assert_eq!(runtime.api_key, "qianwen-key");
    }

    #[test]
    fn bare_model_override_stays_on_the_current_provider() {
        let mut config: atomcode_config::config::Config = toml::from_str(
            r#"
                default_provider = "deepseek"

                [providers.deepseek]
                type = "openai"
                model = "deepseek-flash"
                base_url = "https://deepseek.example/v1"
            "#,
        )
        .unwrap();

        apply_cli_runtime_overrides(&mut config, None, Some("another-model")).unwrap();

        assert_eq!(config.providers["deepseek"].model, "another-model");
        assert_eq!(config.default_provider, "deepseek");
    }

    #[test]
    fn qualified_model_for_another_account_fails_before_requesting() {
        let mut config: atomcode_config::config::Config = toml::from_str(
            r#"
                default_model = "deepseek/flash"

                [provider_accounts.deepseek]
                provider = "openai"
                base_url = "https://deepseek.example/v1"

                [models."deepseek/flash"]
                account = "deepseek"
                model = "deepseek-flash"
                context_window = 131072

                [provider_accounts.qianwenai]
                provider = "anthropic"
                base_url = "https://qianwen.example/v1"

                [models."qianwenai/other-model"]
                account = "qianwenai"
                model = "other-model"
                context_window = 131072
            "#,
        )
        .unwrap();

        let error =
            apply_cli_runtime_overrides(&mut config, None, Some("qianwenai/unconfigured-model"))
                .unwrap_err();

        assert!(error.to_string().contains("`--provider <"));
        assert_eq!(config.default_model.as_deref(), Some("deepseek/flash"));
    }

    #[test]
    fn explicit_provider_keeps_precedence_over_qualified_model_override() {
        let mut config: atomcode_config::config::Config = toml::from_str(
            r#"
                default_model = "deepseek/flash"

                [provider_accounts.deepseek]
                provider = "openai"
                base_url = "https://deepseek.example/v1"

                [models."deepseek/flash"]
                account = "deepseek"
                model = "deepseek-flash"
                context_window = 131072

                [provider_accounts.qianwenai]
                provider = "anthropic"
                base_url = "https://qianwen.example/v1"

                [models."qianwenai/qwen3.8-flash"]
                account = "qianwenai"
                model = "qwen3.8-flash"
                context_window = 131072
            "#,
        )
        .unwrap();

        apply_cli_runtime_overrides(
            &mut config,
            Some("deepseek/flash"),
            Some("qianwenai/qwen3.8-flash"),
        )
        .unwrap();

        assert_eq!(
            config.models["deepseek/flash"].model,
            "qianwenai/qwen3.8-flash"
        );
        assert_eq!(config.default_model.as_deref(), Some("deepseek/flash"));
    }

    #[test]
    fn ascii_short_unchanged() {
        assert_eq!(truncate_log_line("hello", 10), "hello");
    }

    #[test]
    fn ascii_long_truncated_with_ellipsis() {
        assert_eq!(truncate_log_line("0123456789abcdef", 10), "0123456789...");
    }

    #[test]
    fn newlines_become_spaces() {
        assert_eq!(truncate_log_line("a\nb\nc", 10), "a b c");
    }

    #[test]
    fn mixed_ascii_cjk_truncates_at_char_boundary() {
        // 8 chars: ['a','b','c','计','算','d','e','f']; max 5 → "abc计算..."
        assert_eq!(truncate_log_line("abc计算def", 5), "abc计算...");
    }

    /// Regression test for panic at `crates/atomcode-cli/src/main.rs:272:42`:
    /// "byte index 500 is not a char boundary; it is inside '计' (bytes 498..501)".
    /// Triggered when ToolCallResult output was a CJK-heavy string > 500 bytes
    /// and the old code did `trimmed[..500]` (byte slice). Pure CJK at 3 bytes
    /// per char means almost any 500-byte cut lands inside a multi-byte char.
    #[test]
    fn cjk_truncation_does_not_panic() {
        let s: String = "计算".repeat(500); // 1000 chars, 3000 bytes
        let result = truncate_log_line(&s, 500);
        assert_eq!(result.chars().count(), 503); // 500 + "..."
        assert!(result.ends_with("..."));
    }

    /// Regression test for cwd-override bug: when no `-C` is given, working dir
    /// must equal `std::env::current_dir()`. Old code silently substituted the
    /// first line of `~/.atomcode/recent_dirs.txt`, breaking `atomcode -p` from
    /// any directory that wasn't the TUI's last-visited project.
    #[test]
    fn resolve_working_dir_uses_cwd_when_no_cli_dir() {
        let expected = std::env::current_dir().unwrap();
        assert_eq!(resolve_working_dir(None), expected);
    }

    #[test]
    fn resolve_working_dir_honors_cli_dir() {
        let temp = std::env::temp_dir();
        let canon = atomcode_capabilities::pathnorm::canonicalize(&temp).unwrap_or(temp.clone());
        assert_eq!(resolve_working_dir(Some(temp)), canon);
    }

    #[test]
    fn resolve_working_dir_falls_back_to_input_when_canonicalize_fails() {
        // Use a non-existent path so canonicalize() returns Err and the
        // function falls back to the raw input rather than panicking.
        let bogus = PathBuf::from("/nonexistent/atomcode-test-path-xyzzy");
        assert_eq!(resolve_working_dir(Some(bogus.clone())), bogus);
    }

    /// Verify that std::fs::read_to_string reads a temp file correctly,
    /// which is the core of --prompt-file. This is a unit-level stand-in for
    /// the integration test (full CLI parse requires a running provider).
    #[test]
    fn prompt_file_read_preserves_trailing_newline() {
        use std::io::Write as _;
        let path = std::env::temp_dir().join("atomcode_test_prompt_file.txt");
        let content = "fix the bug\n";
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(content.as_bytes()).unwrap();
        }
        let read_back = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(
            read_back, content,
            "--prompt-file must preserve trailing newline (unlike bash $(...))"
        );
    }

    // ---- format_thinking_chunk / close_thinking_chunk ----
    //
    // Regression suite for the "one word per line" bug in headless verbose
    // output. The old `eprintln!("[thinking] {}", text)` printed a fresh
    // prefix + trailing newline for every streaming chunk, so a streaming
    // reasoning model produced output like:
    //
    //   [thinking] are
    //   [thinking] already
    //   [thinking] configured
    //
    // The new formatter must keep a single line open across many tiny
    // chunks until something else (text, tool call, turn complete, etc.)
    // explicitly closes it.

    /// Streaming many single-token chunks must produce ONE line, not N.
    #[test]
    fn thinking_chunks_stream_onto_single_line() {
        let mut buf = String::new();
        let mut open = false;
        for tok in ["are", " already", " configured", " and", " what"] {
            format_thinking_chunk(&mut buf, &mut open, tok);
        }
        assert_eq!(buf, "[thinking] are already configured and what");
        assert!(open, "line should remain open until something closes it");
    }

    /// A non-reasoning event must close the line with a single newline.
    #[test]
    fn close_appends_newline_and_clears_open() {
        let mut buf = String::new();
        let mut open = false;
        format_thinking_chunk(&mut buf, &mut open, "hello");
        close_thinking_chunk(&mut buf, &mut open);
        assert_eq!(buf, "[thinking] hello\n");
        assert!(!open);
        // Closing again is a no-op (idempotent).
        close_thinking_chunk(&mut buf, &mut open);
        assert_eq!(buf, "[thinking] hello\n");
    }

    /// Embedded newlines inside a chunk must produce a re-prefixed next line.
    #[test]
    fn embedded_newline_reprefixes_next_line() {
        let mut buf = String::new();
        let mut open = false;
        format_thinking_chunk(&mut buf, &mut open, "first line\nsecond line");
        assert_eq!(buf, "[thinking] first line\n[thinking] second line");
        assert!(open);
    }

    /// A chunk ending with `\n` closes the line; the next chunk must
    /// re-introduce the `[thinking] ` prefix.
    #[test]
    fn trailing_newline_closes_and_next_chunk_reprefixes() {
        let mut buf = String::new();
        let mut open = false;
        format_thinking_chunk(&mut buf, &mut open, "para1\n");
        assert!(!open, "trailing newline should close the line");
        format_thinking_chunk(&mut buf, &mut open, "para2");
        assert_eq!(buf, "[thinking] para1\n[thinking] para2");
        assert!(open);
    }

    /// Empty chunks must be skipped without emitting a stray prefix.
    #[test]
    fn empty_chunk_is_noop() {
        let mut buf = String::new();
        let mut open = false;
        format_thinking_chunk(&mut buf, &mut open, "");
        assert_eq!(buf, "");
        assert!(!open);
        // Still no prefix after empty input.
        format_thinking_chunk(&mut buf, &mut open, "x");
        assert_eq!(buf, "[thinking] x");
    }

    /// CJK content (common in Chinese reasoning models) must not break the
    /// single-line invariant — every char-level chunk just appends.
    #[test]
    fn cjk_chunks_stream_correctly() {
        let mut buf = String::new();
        let mut open = false;
        for tok in ["先", "看", "看", "你", "当前的", "环境"] {
            format_thinking_chunk(&mut buf, &mut open, tok);
        }
        assert_eq!(buf, "[thinking] 先看看你当前的环境");
    }

    /// Simulated end-to-end event sequence: thinking deltas, then a tool
    /// call. The tool call must appear on its OWN line, not mashed onto
    /// the tail of the thinking text.
    #[test]
    fn thinking_followed_by_tool_call_is_separated() {
        let mut buf = String::new();
        let mut open = false;
        format_thinking_chunk(&mut buf, &mut open, "I should");
        format_thinking_chunk(&mut buf, &mut open, " check");
        format_thinking_chunk(&mut buf, &mut open, " the file");
        // Now a non-reasoning event arrives → close, then emit it.
        close_thinking_chunk(&mut buf, &mut open);
        buf.push_str("[tool→ read_file]\n");
        assert_eq!(
            buf,
            "[thinking] I should check the file\n[tool→ read_file]\n"
        );
    }
}

#[cfg(test)]
mod retired_screen_tests {
    use super::Cli;
    use clap::{CommandFactory, Parser};

    #[test]
    fn the_retired_flag_is_an_unknown_argument() {
        let error = Cli::try_parse_from(["atomcode", "--classic", "-p", "hello"])
            .err()
            .expect("the retired flag must be rejected");
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        let help = Cli::command().render_long_help().to_string();
        assert!(!help.contains("--classic"));
        assert!(help.contains("--tui"));
    }
}
