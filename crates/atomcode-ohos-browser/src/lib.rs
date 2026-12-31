//! HarmonyOS PC's browser, reached through the device-side ability manager `aa`.
//!
//! Both `atomcode-auth`'s OAuth `open_browser` and `atomcode-capabilities`'s
//! `open_local_url` / MCP OAuth opener delegate here so the device-specific `aa`
//! contract has one owner, without `capabilities`'s `tools`/`mcp` features having
//! to pull `atomcode-auth` (and its HTTP/TLS stack) or vice versa.
//!
//! Two details are load-bearing and verified on HarmonyOS PC (#1680):
//! - `-a MainAbility` and `-A ohos.want.action.viewData` must both be present:
//!   the bundle-only implicit form answers `start ability successfully` without
//!   loading the page.
//! - `/bin/aa` is the signed ELF, while `/usr/bin/aa` is a shell wrapper that can
//!   lack a valid shebang interpreter (or a shebang at all). `run_aa` handles the
//!   EACCES/ENOEXEC script and PATH fallbacks without passing URLs through a shell.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const OHOS_BROWSER_BUNDLE: &str = "com.huawei.hmos.browser";
pub const OHOS_BROWSER_ABILITY: &str = "MainAbility";
pub const OHOS_BROWSER_ACTION: &str = "ohos.want.action.viewData";

const AA_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Submit `url` to HarmonyOS PC's stock browser and check `aa`'s exit status.
///
/// Blocks up to 5 seconds; callers on an async runtime thread should wrap this
/// in `spawn_blocking` (or call `open_local_url`, which already does).
pub fn open_url(url: &str) -> Result<(), String> {
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err("refusing to open a non-web URL in the browser".into());
    }
    let mut cmd = Command::new(ohos_aa_program(Path::new("/bin/aa").is_file()));
    for arg in ohos_aa_argv(url) {
        cmd.arg(arg);
    }
    run_aa(cmd, AA_TIMEOUT)
}

/// The argv that hands `url` to HarmonyOS PC's browser through the device-side
/// ability manager. One function so the shape is assertable: drop `-a` or `-A`
/// and `aa` still answers success while the page never loads — a regression no
/// spawn-level test could catch, which is why the argv is pinned by a test.
pub fn ohos_aa_argv(url: &str) -> Vec<String> {
    vec![
        "start".into(),
        "-a".into(),
        OHOS_BROWSER_ABILITY.into(),
        "-b".into(),
        OHOS_BROWSER_BUNDLE.into(),
        "-A".into(),
        OHOS_BROWSER_ACTION.into(),
        "-U".into(),
        url.into(),
    ]
}

/// Which `aa` to invoke. The device ships `/bin/aa` — the real signed ELF — and
/// `/usr/bin/aa`, a wrapper whose first line is `# aa`, not a shebang, so a bare
/// `execve` on it dies with ENOEXEC and every call pays the fallback round-trip
/// before reaching the same binary. Prefer the ELF when it exists as a file;
/// keep `aa` (PATH) as the default elsewhere. Pure so the choice is testable.
pub fn ohos_aa_program(bin_aa_is_file: bool) -> &'static str {
    if bin_aa_is_file {
        "/bin/aa"
    } else {
        "aa"
    }
}

/// Resolve a shell wrapper after an exec failure. ENOENT may mean its shebang
/// interpreter is missing; ENOEXEC can also mean a text wrapper has no shebang.
/// Never feed a binary (including one for the wrong CPU) to the shell.
pub fn script_path(cmd: &Command, allow_plain_text: bool) -> Option<PathBuf> {
    use std::io::Read;
    let program = Path::new(cmd.get_program());
    let paths: Vec<PathBuf> = if program.components().count() > 1 || program.is_absolute() {
        vec![program.into()]
    } else {
        let path = match cmd.get_envs().find(|(key, _)| *key == "PATH") {
            Some((_, value)) => value?.to_os_string(),
            None => std::env::var_os("PATH")?,
        };
        std::env::split_paths(&path)
            .map(|dir| dir.join(program))
            .collect()
    };
    // Match exec's first executable PATH entry, rather than skipping a broken
    // binary and accidentally running a different wrapper later on PATH.
    let path = paths.into_iter().find(|path| {
        let Ok(meta) = path.metadata() else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                return false;
            }
        }
        true
    })?;
    let mut prefix = Vec::new();
    std::fs::File::open(&path)
        .ok()?
        .take(4096)
        .read_to_end(&mut prefix)
        .ok()?;
    let text = !prefix.is_empty()
        && prefix
            .iter()
            .all(|byte| !byte.is_ascii_control() || matches!(*byte, b'\n' | b'\r' | b'\t'));
    (prefix.starts_with(b"#!") || allow_plain_text && text).then_some(path)
}

/// Copy the env/cwd contract of `cmd` onto a replacement command, so every spawn
/// path (direct, `sh`-interpreted, PATH retry) behaves identically.
fn inherit_command_context(cmd: &Command, to: &mut Command) {
    for (key, value) in cmd.get_envs() {
        if let Some(value) = value {
            to.env(key, value);
        } else {
            to.env_remove(key);
        }
    }
    if let Some(cwd) = cmd.get_current_dir() {
        to.current_dir(cwd);
    }
}

/// Interpret the verified wrapper itself, rather than exec'ing it again and
/// consulting the same broken shebang. URL arguments are never shell source.
fn shell_fallback_command(cmd: &Command, path: &Path) -> Command {
    let mut sh = Command::new("sh");
    sh.arg(path).args(cmd.get_args());
    inherit_command_context(cmd, &mut sh);
    sh
}

/// A failed start can be reported on stdout with exit status zero. File-backed
/// diagnostics avoid pipe-fill and inherited-pipe hangs. Read a bounded prefix.
pub fn run_aa(mut cmd: Command, timeout: std::time::Duration) -> Result<(), String> {
    use std::io::Read;
    let output = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    let diagnostics = output.reopen().map_err(|e| e.to_string())?;
    cmd.stdin(std::process::Stdio::null())
        .stdout(diagnostics.try_clone().map_err(|e| e.to_string())?)
        .stderr(diagnostics);
    // Stream reconfiguration and the sh-interpretation fallback are shared by
    // every failure path below, so a retry behaves like the original attempt:
    // same diagnostics file, same env/cwd contract.
    let spawn_streams = |command: &mut Command| -> std::io::Result<std::process::Child> {
        let diagnostics = output
            .reopen()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        command
            .stdin(std::process::Stdio::null())
            .stdout(
                diagnostics
                    .try_clone()
                    .map_err(|e| std::io::Error::other(e.to_string()))?,
            )
            .stderr(diagnostics)
            .spawn()
    };
    let script_interpret =
        |command: &Command, trigger: &std::io::Error| -> Result<std::process::Child, String> {
            let path = script_path(command, trigger.raw_os_error() == Some(8))
                .ok_or_else(|| format!("{trigger}: no shell script to interpret"))?;
            spawn_streams(&mut shell_fallback_command(command, &path)).map_err(|e| e.to_string())
        };
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        // `ohos_aa_program` picks `/bin/aa` only when it stat's as a file, but it
        // may still lack the exec bit (EACCES). Retrying the plain PATH `aa`
        // keeps the selection from being a new failure surface; the retry
        // inherits the same env/cwd contract. Only EACCES goes here: ENOENT on an
        // absolute path must keep failing ("a missing command must never turn
        // into success", pinned by `aa_checks_failures_…`'s missing case), and
        // ENOEXEC belongs to script_interpret for every program — an absolute #!
        // script with a missing interpreter relies on it. The retry's own 2|8
        // re-enters script_interpret: ENOEXEC may be a text wrapper without a
        // shebang, while binaries and missing commands must remain errors.
        Err(error)
            if matches!(error.raw_os_error(), Some(13))
                && Path::new(cmd.get_program()).is_absolute() =>
        {
            let mut via_path = Command::new("aa");
            via_path.args(cmd.get_args());
            inherit_command_context(&cmd, &mut via_path);
            match spawn_streams(&mut via_path) {
                Ok(child) => child,
                Err(retry) if matches!(retry.raw_os_error(), Some(2 | 8)) => {
                    script_interpret(&via_path, &retry)
                        .map_err(|why| format!("{error}; PATH fallback: {why}"))?
                }
                Err(retry) => return Err(format!("{error}; PATH fallback: {retry}")),
            }
        }
        // ENOENT (a `#!` script whose interpreter is missing) and ENOEXEC on any
        // program: interpret the verified script through `sh` rather than
        // exec'ing it again into the same error.
        Err(error) if matches!(error.raw_os_error(), Some(2 | 8)) => {
            script_interpret(&cmd, &error)?
        }
        Err(error) => return Err(error.to_string()),
    };
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // OAuth callers log errors. An aa wrapper may echo the entire
                // -U argument, including the authorization state or WebUI token.
                if !status.success() && cmd.get_args().any(|arg| arg == "-U") {
                    return Err(format!("aa exited with {status}"));
                }
                let mut raw = Vec::new();
                output
                    .reopen()
                    .and_then(|file| file.take(4096).read_to_end(&mut raw))
                    .map_err(|e| format!("cannot read aa response: {e}"))?;
                if !status.success() {
                    return Err(exit_status_error(&status, &raw));
                }
                // HarmonyOS PC 6.1 returns 0 even for a missing ability.
                // Some successful wrappers are silent.
                for line in String::from_utf8_lossy(&raw).lines() {
                    let line = line.trim_start().to_ascii_lowercase();
                    if line.starts_with("error:") || line.starts_with("error code:") {
                        return Err("aa failed to start the browser ability".into());
                    }
                }
                return Ok(());
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(error) => error.to_string(),
                    _ => "aa timed out while submitting the browser request".into(),
                });
            }
        }
    }
}

/// Build the non-zero-exit diagnostic from raw bytes: non-UTF-8 stderr from `aa`
/// or an `sh` script must degrade to replacement characters rather than losing
/// the whole message via `read_to_string` + `let _`.
fn exit_status_error(status: &std::process::ExitStatus, raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let detail = text.trim();
    if detail.is_empty() {
        format!("aa exited with {status}")
    } else {
        format!("aa exited with {status}: {detail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_url_refuses_non_web_schemes_before_spawning_aa() {
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:a@example.com",
            "about:blank",
        ] {
            let error = open_url(url).unwrap_err();
            assert!(error.contains("non-web URL"), "{url}: {error}");
        }
    }

    #[test]
    fn argv_pins_ability_bundle_and_view_action() {
        let argv = ohos_aa_argv("http://127.0.0.1:20001/?token=a&b=c");
        let pairs: Vec<(&str, &str)> = argv
            .windows(2)
            .filter_map(|w| match w[0].as_str() {
                "-a" | "-b" | "-A" | "-U" => Some((w[0].as_str(), w[1].as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("-a", OHOS_BROWSER_ABILITY),
                ("-b", OHOS_BROWSER_BUNDLE),
                ("-A", OHOS_BROWSER_ACTION),
                ("-U", "http://127.0.0.1:20001/?token=a&b=c"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn exit_status_error_keeps_non_utf8_and_trims_empty_tail() {
        let status = Command::new("sh").arg("-c").arg("exit 7").status().unwrap();
        assert!(!status.success());
        let non_utf8 = exit_status_error(&status, b"\xff\xfenot-utf8\n");
        assert!(non_utf8.contains("not-utf8"), "{non_utf8}");
        assert!(non_utf8.contains('\u{FFFD}'), "{non_utf8}");
        let empty = exit_status_error(&status, b"\n");
        assert_eq!(empty, format!("aa exited with {status}"));
        assert!(!empty.ends_with(": "));
    }

    #[cfg(unix)]
    #[test]
    fn failed_url_dispatch_does_not_echo_credentials() {
        let mut command = Command::new("sh");
        command.args(["-c", r#"echo "$@" >&2; exit 42"#, "aa"]);
        command.args(ohos_aa_argv("http://127.0.0.1/?token=private-test-value"));
        let error = run_aa(command, AA_TIMEOUT).unwrap_err();
        assert!(error.contains("42"));
        assert!(!error.contains("private-test-value"));
    }

    #[cfg(unix)]
    #[test]
    fn aa_zero_exit_does_not_hide_a_rejected_ability() {
        for (response, accepted) in [
            (
                "error: failed to start ability.\nError Code:10104001",
                false,
            ),
            ("  Error Code:10104001  Error Message:missing", false),
            ("start ability successfully.", true),
            ("", true),
        ] {
            let mut command = Command::new("sh");
            command.args(["-c", r#"echo "$1""#, "aa", response]);
            assert_eq!(run_aa(command, AA_TIMEOUT).is_ok(), accepted, "{response}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn run_aa_checks_exit_status_missing_command_and_script_fallbacks() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        assert!(run_aa(Command::new(dir.path().join("missing-aa")), AA_TIMEOUT).is_err());

        let script = dir.path().join("fake-aa");
        std::fs::write(&script, "#!/bin/sh\necho rejected >&2\nexit 42\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let error = run_aa(Command::new(&script), AA_TIMEOUT).unwrap_err();
        assert!(
            error.contains("42") && error.contains("rejected"),
            "{error}"
        );

        // Plain text without a shebang runs through `sh` on ENOEXEC.
        std::fs::write(&script, "exit 0\n").unwrap();
        assert!(run_aa(Command::new(&script), AA_TIMEOUT).is_ok());

        // EACCES falls back to PATH `aa`; when PATH has no `aa` it reports both.
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut blocked = Command::new(&script);
        blocked.env("PATH", dir.path());
        let error = run_aa(blocked, AA_TIMEOUT).unwrap_err();
        assert!(error.contains("PATH fallback"), "{error}");
    }
}
