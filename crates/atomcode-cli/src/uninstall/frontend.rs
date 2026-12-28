//! `atomcode uninstall` subcommand entry point.
//!
//! Spec: docs/superpowers/specs/2026-05-08-uninstall-design.md
//! Plan: docs/superpowers/plans/2026-05-08-uninstall-feature.md

use super::{
    actions::{PlatformSelfDelete, SelfDeleteStrategy},
    paths::atomcode_dir,
    scan::scan,
    Decisions, ExecuteContext, Group, Outcome,
};
use atomcode_i18n::product::{t, t_verbatim, Msg};
use atomcode_updater::current_exe_path;

pub struct Args {
    pub yes: bool,
    pub purge: bool,
    pub keep_data: bool,
    pub dry_run: bool,
}

const EXIT_USER_DECLINED: u8 = 1;
const EXIT_BAD_ARGS: u8 = 2;
const EXIT_PARTIAL_FAIL: u8 = 3;
// EXIT_FATAL: u8 = 4 — bubbled up via anyhow::Error and the caller's process exit code.

pub fn run(args: Args) -> anyhow::Result<()> {
    use is_terminal::IsTerminal;
    let tty = std::io::stdin().is_terminal();

    if args.purge && args.keep_data {
        eprintln!("{}", t(Msg::UninstallPurgeConflict));
        std::process::exit(EXIT_BAD_ARGS as i32);
    }

    let mode = decision_mode(&args, tty);
    let tty_mode = matches!(mode, DecisionMode::Tty);
    let decisions = match mode {
        DecisionMode::Tty => None,
        DecisionMode::Flag(d) => Some(d),
        DecisionMode::AbortNoTty => {
            eprintln!("{}", t(Msg::UninstallNoTty));
            std::process::exit(EXIT_BAD_ARGS as i32);
        }
    };

    let exe = current_exe_path()?;
    let data_dir = atomcode_dir();
    let plan = scan(&exe, &data_dir)?;

    if args.dry_run {
        print_plan(&plan, decisions.unwrap_or(Decisions::DEFAULTS));
        return Ok(());
    }

    let final_decisions = match decisions {
        Some(d) => d,
        None => match prompt_user(&plan)? {
            Some(d) => d,
            None => std::process::exit(EXIT_USER_DECLINED as i32),
        },
    };

    if !final_decisions.binary {
        eprintln!("{}", t(Msg::UninstallBinaryRequired));
        std::process::exit(EXIT_USER_DECLINED as i32);
    }

    // Held until this function returns, through the cleanup below.
    let webui_service = lock_webui_service();
    if tty_mode {
        if !confirm_and_kill_running_processes(&webui_service)? {
            eprintln!("{}", t(Msg::UninstallAbortedProcesses));
            std::process::exit(EXIT_USER_DECLINED as i32);
        }
    } else {
        remove_webui_service(&webui_service);
    }

    let ctx = build_context(&plan)?;

    let strategy: Box<dyn SelfDeleteStrategy> = Box::new(PlatformSelfDelete);
    let outcome = super::execute(&plan, final_decisions, strategy.as_ref(), Some(ctx))?;
    print_summary(&outcome, args.purge);

    if !outcome.failed.is_empty() {
        std::process::exit(EXIT_PARTIAL_FAIL as i32);
    }
    Ok(())
}

enum DecisionMode {
    Tty,
    Flag(Decisions),
    AbortNoTty,
}

fn decision_mode(args: &Args, tty: bool) -> DecisionMode {
    if args.purge {
        return DecisionMode::Flag(Decisions::PURGE);
    }
    if args.keep_data {
        return DecisionMode::Flag(Decisions::KEEP_DATA);
    }
    if args.yes {
        return DecisionMode::Flag(Decisions::DEFAULTS);
    }
    if args.dry_run {
        return DecisionMode::Flag(Decisions::DEFAULTS);
    }
    if !tty {
        return DecisionMode::AbortNoTty;
    }
    DecisionMode::Tty
}

/// Take the WebUI service lock for the rest of the uninstall: an install
/// started from another terminal in the middle would interleave with the
/// cleanup. Nothing has been changed when this fails.
fn lock_webui_service() -> crate::webui_service::OperationLock {
    match crate::webui_service::lock_operation() {
        Ok(lock) => lock,
        Err(error) => {
            eprintln!(
                "{}",
                t(Msg::UninstallLockFailed {
                    error: &format!("{error:#}"),
                })
            );
            std::process::exit(EXIT_PARTIAL_FAIL as i32);
        }
    }
}

/// Remove the resident WebUI service, if any. Runs once the uninstall is
/// confirmed and before processes are killed: a login agent would start a
/// killed WebUI server again, and its copy of the binary would outlive the
/// uninstall. When that fails nothing else is removed: the service may still
/// be registered or running from under the files.
fn remove_webui_service(lock: &crate::webui_service::OperationLock) {
    let removed = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(crate::webui_service::remove_if_installed(lock))
    });
    match removed {
        Ok(Some(message)) => println!("{message}"),
        Ok(None) => {}
        Err(error) => {
            eprintln!(
                "{}",
                t_verbatim(Msg::UninstallWebuiServiceFailed {
                    error: &format!("{error:#}"),
                })
            );
            std::process::exit(EXIT_PARTIAL_FAIL as i32);
        }
    }
}

fn confirm_and_kill_running_processes(
    webui_service: &crate::webui_service::OperationLock,
) -> anyhow::Result<bool> {
    use super::actions::{kill_process, list_atomcode_processes};
    use std::io::{BufRead, Write};

    let procs = list_atomcode_processes();
    if procs.is_empty() {
        remove_webui_service(webui_service);
        return Ok(true);
    }

    println!("{}", t(Msg::UninstallFound { count: procs.len() }));
    for p in &procs {
        println!("  pid {}  {}", p.pid, p.name);
    }
    print!("{}", t(Msg::UninstallKillPrompt));
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    if !line.trim().eq_ignore_ascii_case("y") {
        return Ok(false);
    }
    remove_webui_service(webui_service);
    // The service's server is gone by now; killing its old pid would fail.
    for p in list_atomcode_processes() {
        if let Err(e) = kill_process(p.pid) {
            #[cfg(windows)]
            {
                eprintln!(
                    "{}",
                    t(Msg::UninstallKillFailed {
                        pid: p.pid,
                        error: &e.to_string()
                    })
                );
                return Ok(false); // Windows: must succeed or rename will fail
            }
            #[cfg(not(windows))]
            {
                eprintln!(
                    "{}",
                    t(Msg::UninstallKillFailedContinuing {
                        pid: p.pid,
                        error: &e.to_string(),
                    })
                );
            }
        }
    }
    Ok(true)
}

// ----- Task 9 implementations -----

fn print_plan(plan: &super::scan::Plan, decisions: Decisions) {
    println!("{}", t(Msg::UninstallDryRun));

    print_group(
        plan,
        Group::Binary,
        &t(Msg::UninstallGroupBinaryLabel),
        decisions.binary,
    );
    print_group(
        plan,
        Group::Credentials,
        &t(Msg::UninstallGroupCredentialsLabel),
        decisions.credentials,
    );
    print_group(
        plan,
        Group::State,
        &t(Msg::UninstallGroupStateLabel),
        decisions.state,
    );
    print_group(
        plan,
        Group::Rest,
        &t(Msg::UninstallGroupRestLabel),
        decisions.rest && plan.owns_data_dir(),
    );
}

fn print_group(plan: &super::scan::Plan, g: Group, label: &str, will_remove: bool) {
    let items: Vec<_> = plan.items.iter().filter(|i| i.group == g).collect();
    if items.is_empty() {
        return;
    }
    println!(
        "{label}  [{}]",
        if will_remove {
            t(Msg::UninstallWillRemove)
        } else {
            t(Msg::UninstallKeep)
        }
    );
    for it in &items {
        let mark = if it.needs_privilege { " (sudo)" } else { "" };
        println!(
            "  {}  ({}){}",
            it.path.display(),
            human_size(it.size_bytes),
            mark
        );
    }
    println!();
}

fn human_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.1} {}", v, UNITS[u])
    }
}

fn prompt_user(plan: &super::scan::Plan) -> anyhow::Result<Option<Decisions>> {
    use std::io::{BufRead, Write};

    println!("{}", t(Msg::UninstallBanner));

    let g1 = ask_group(plan, Group::Binary, &t(Msg::UninstallGroupBinaryQ), true)?;
    if !g1 {
        eprintln!("{}", t(Msg::UninstallGroupDeclined));
        return Ok(None);
    }
    let g2 = ask_group(
        plan,
        Group::Credentials,
        &t(Msg::UninstallGroupCredentialsQ),
        false,
    )?;
    let g3 = ask_group(plan, Group::State, &t(Msg::UninstallGroupStateQ), true)?;

    println!("{}", t(Msg::UninstallSummaryHeader));
    summarize_decision(plan, Group::Binary, true);
    summarize_decision(plan, Group::Credentials, g2);
    summarize_decision(plan, Group::State, g3);
    summarize_decision(plan, Group::Rest, false);

    print!("{}", t(Msg::UninstallContinuePrompt));
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    if !line.trim().eq_ignore_ascii_case("y") {
        return Ok(None);
    }
    Ok(Some(Decisions {
        binary: true,
        credentials: g2,
        state: g3,
        rest: false,
    }))
}

fn ask_group(
    plan: &super::scan::Plan,
    g: Group,
    prompt: &str,
    default_yes: bool,
) -> anyhow::Result<bool> {
    use std::io::{BufRead, Write};
    let items: Vec<_> = plan.items.iter().filter(|i| i.group == g).collect();
    if items.is_empty() {
        return Ok(default_yes);
    }
    println!("\n{prompt}");
    for it in &items {
        let mark = if it.needs_privilege { " (sudo)" } else { "" };
        println!(
            "  {}  ({}){}",
            it.path.display(),
            human_size(it.size_bytes),
            mark
        );
    }
    let prompt_suffix = if default_yes { "[Y/n]" } else { "[y/N]" };
    print!(
        "{}",
        t(Msg::UninstallProceed {
            suffix: prompt_suffix
        })
    );
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let answer = line.trim();
    Ok(match answer {
        "" => default_yes,
        s if s.eq_ignore_ascii_case("y") || s.eq_ignore_ascii_case("yes") => true,
        s if s.eq_ignore_ascii_case("n") || s.eq_ignore_ascii_case("no") => false,
        _ => default_yes,
    })
}

fn summarize_decision(plan: &super::scan::Plan, g: Group, will_remove: bool) {
    let count = plan.items.iter().filter(|i| i.group == g).count();
    if count == 0 {
        return;
    }
    let action = if will_remove {
        t(Msg::UninstallActionRemove)
    } else {
        t(Msg::UninstallActionKeep)
    };
    let label = match g {
        Group::Binary => t(Msg::UninstallLabelBinary),
        Group::Credentials => t(Msg::UninstallLabelCredentials),
        Group::State => t(Msg::UninstallLabelState),
        Group::Rest => t(Msg::UninstallLabelRest),
    };
    println!(
        "{}",
        t(Msg::UninstallSummaryLine {
            action: &action,
            count,
            label: &label,
        })
    );
}

fn print_summary(outcome: &Outcome, purged: bool) {
    println!("\n──────────────────");
    if !outcome.removed.is_empty() {
        println!("{}", t(Msg::UninstallRemoved));
        for p in &outcome.removed {
            println!("  {}", p.display());
        }
    }
    if !outcome.kept.is_empty() {
        let why = if purged {
            Msg::UninstallKeptOtherFolder
        } else {
            Msg::UninstallKeptPurge
        };
        println!("{}", t(why));
        for p in &outcome.kept {
            println!("  {}", p.display());
        }
    }
    if !outcome.failed.is_empty() {
        println!("{}", t(Msg::UninstallFailed));
        for (p, e) in &outcome.failed {
            println!("  {}  ({})", p.display(), e);
        }
    }
    if !outcome.backups.is_empty() {
        println!("{}", t(Msg::UninstallBackups));
        for p in &outcome.backups {
            println!("  {}", p.display());
        }
    }
}

fn build_context(plan: &super::scan::Plan) -> anyhow::Result<ExecuteContext> {
    // `mut` is only used by the `#[cfg(unix)]` branch below — Windows
    // builds compile this as a never-mutated `Vec`. Suppress the lint
    // there rather than duplicate the let with cfg gates.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut rc_files = Vec::new();
    #[cfg(unix)]
    {
        let prefix = plan
            .binary_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let rc = super::paths::unix_rc_paths();
        for path in [rc.zshrc, rc.bashrc] {
            if path.exists() {
                rc_files.push((path, prefix.clone()));
            }
        }
    }
    let _ = plan; // suppress unused-var warning on non-unix builds
    let ctx = ExecuteContext {
        rc_files,
        #[cfg(windows)]
        windows_install_dir_literal: plan
            .binary_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned()),
        #[cfg(windows)]
        windows_install_dir_expanded: plan
            .binary_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned()),
    };
    Ok(ctx)
}
