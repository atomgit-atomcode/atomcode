//! Managed child process for external-agent drivers.
//!
//! A thin wrapper over `tokio::process::Child` that reaps the WHOLE process tree
//! on cancel/timeout — the external agents (`codex`, `claude`) themselves spawn
//! grandchildren (language servers, tool subprocesses) that a direct-child kill
//! would orphan. This mirrors the reaping the bash tool already does:
//!
//! - Windows: a kill-on-close Job Object (`process_utils`); dropping the guard
//!   or an explicit `kill_tree()` reaps the tree, with a `taskkill /T` fallback.
//! - Unix: `setsid()` in `pre_exec` makes the child its own pgroup leader so
//!   `killpg(pid)` reaches detached grandchildren; `kill_on_drop` covers the
//!   direct child.
//!
//! Phase 1 / T1.2 of the external-agent subagent-driver spec. This is the shared
//! subprocess primitive; the Codex / Claude Code adapters (T1.3 / T1.4) build on
//! it.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio_util::sync::CancellationToken;

use super::SubagentError;

/// Keep at most this many bytes of stderr for a failure message.
pub const STDERR_TAIL_CAP: usize = 2000;

/// A raw line or Claude response can include JSON escaping and metadata in
/// addition to the answer. Bound the envelope separately from the final text.
pub(super) const MAX_PROTOCOL_BYTES: usize = 1024 * 1024;

pub(super) fn output_too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "external agent output exceeded the size limit",
    )
}

/// Grace to reap the child AFTER both its pipes have closed. Once stdout+stderr
/// hit EOF the process is exiting; this bounds the wait for the exit status
/// WITHOUT re-arming the full run timeout (which would let a wedged post-close
/// child stall for up to ~2× the configured ceiling). Generous enough for a
/// normal teardown (flush the `-o` file, reap the agent's own subprocesses).
const POST_DRAIN_GRACE: Duration = Duration::from_secs(30);

/// Whether the child gets a writable stdin pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdinMode {
    /// stdin is `/dev/null` (the agent takes its prompt via args).
    Null,
    /// stdin is a pipe (for a JSON-RPC / streaming protocol).
    Piped,
}

/// What a program's file may be called on Windows. An npm install puts `codex.cmd`
/// on `PATH`, beside a `codex` without an extension that only a Unix shell can run.
const WINDOWS_EXTENSIONS: &[&str] = &["exe", "cmd", "bat"];

/// The file that running `bin` by its bare name starts, `None` when `PATH` has none.
///
/// On Unix the file must have an execute bit: a plain data file named `codex` (a
/// download nobody `chmod`ed) is not a runnable agent.
pub(super) fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let dirs = std::env::split_paths(&path);
    if cfg!(windows) {
        // A relative entry would start whatever the opened project calls itself.
        find_in(
            dirs.filter(|dir| dir.is_absolute()),
            bin,
            WINDOWS_EXTENSIONS,
        )
    } else {
        find_in(dirs, bin, &[""])
    }
}

/// The first directory that has the program wins, then the first extension.
fn find_in(dirs: impl Iterator<Item = PathBuf>, bin: &str, extensions: &[&str]) -> Option<PathBuf> {
    dirs.flat_map(|dir| {
        extensions.iter().map(move |ext| match *ext {
            "" => dir.join(bin),
            ext => dir.join(format!("{bin}.{ext}")),
        })
    })
    .find(|file| is_executable_file(file))
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    // On Windows executability is implied by the extension (probed above).
    path.is_file()
}

/// Windows completes a bare name with `.exe` only, so a `.cmd` has to be named in
/// full. The standard library then runs it through `cmd.exe` and quotes for it.
#[cfg(windows)]
fn resolve_for_windows(spec: &mut ChildSpec) -> Result<(), SubagentError> {
    let bare = spec.program.components().count() == 1 && spec.program.extension().is_none();
    if let Some(file) = spec
        .program
        .to_str()
        .filter(|_| bare)
        .and_then(find_on_path)
    {
        spec.program = file;
    }
    let script = spec
        .program
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    if script {
        spec.cwd = crate::pathnorm::strip_verbatim_path(&spec.cwd);
        // cmd.exe cannot stand in a network path: it would start in the Windows
        // directory and the agent would work there.
        if spec.cwd.to_string_lossy().starts_with(r"\\") {
            return Err(SubagentError::SpawnFailed(format!(
                "{} is a batch file, which Windows cannot run in the network path {}. \
                 Map the path to a drive letter, or install the agent as an .exe.",
                spec.program.display(),
                spec.cwd.display()
            )));
        }
    }
    Ok(())
}

/// How to spawn a managed child.
#[derive(Debug, Clone)]
pub struct ChildSpec {
    /// Program to run (resolved binary name or path; looked up on `PATH`).
    pub program: PathBuf,
    /// Arguments.
    pub args: Vec<String>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Extra environment entries (merged onto the inherited environment).
    pub env: Vec<(String, String)>,
    /// stdin disposition.
    pub stdin: StdinMode,
}

impl ChildSpec {
    /// A stdin-null spec (prompt-via-args, the common case for `codex exec` and
    /// `claude -p`).
    pub fn new(program: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: Vec::new(),
            stdin: StdinMode::Null,
        }
    }

    /// Set the argument vector.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }
}

/// Result of racing a child's exit against a timeout and a cancel token.
#[derive(Debug)]
pub enum WaitOutcome {
    /// The child exited on its own; the tree was NOT force-killed.
    Exited(ExitStatus),
    /// The overall timeout elapsed; the tree was killed.
    TimedOut,
    /// The cancel token fired; the tree was killed.
    Cancelled,
}

/// A spawned child whose whole process tree is reaped on drop / cancel / timeout.
pub struct ManagedChild {
    child: Child,
    /// PID captured at spawn: the pgroup leader on Unix, the `taskkill /T`
    /// fallback root on Windows.
    pid: Option<u32>,
    /// The child was already reaped by a completed `wait()`. Once true, the pid
    /// is freed and the OS may recycle it, so `Drop` must NOT `killpg` it (that
    /// could SIGKILL an unrelated recycled process group).
    reaped: bool,
    #[cfg(windows)]
    job: Option<crate::process_utils::JobHandle>,
}

impl ManagedChild {
    /// Spawn the child with piped stdout/stderr and the requested stdin mode.
    /// The tree-reaping machinery is installed before returning.
    pub fn spawn(
        #[cfg_attr(not(windows), allow(unused_mut))] mut spec: ChildSpec,
    ) -> Result<Self, SubagentError> {
        #[cfg(windows)]
        resolve_for_windows(&mut spec)?;
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd.stdin(match spec.stdin {
            StdinMode::Null => Stdio::null(),
            StdinMode::Piped => Stdio::piped(),
        });
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        // No console-window flash per spawn on Windows (headless/daemon). No-op elsewhere.
        crate::process_utils::suppress_console_window(&mut cmd);

        // Unix: setsid in pre_exec so the child leads its own pgroup — killpg then
        // reaches grandchildren the direct-child kill_on_drop would orphan. Mirror
        // the bash tool exactly (async-signal-safe: setsid only, no alloc/locks).
        #[cfg(unix)]
        unsafe {
            // tokio::process::Command::pre_exec (native, no CommandExt needed).
            cmd.pre_exec(|| {
                extern "C" {
                    fn setsid() -> i32;
                }
                setsid();
                Ok(())
            });
        }

        let child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => SubagentError::BinaryNotFound {
                binary: spec.program.display().to_string(),
            },
            std::io::ErrorKind::PermissionDenied => SubagentError::PermissionDenied(format!(
                "could not launch {} in {}: {e}",
                spec.program.display(),
                spec.cwd.display()
            )),
            _ => SubagentError::SpawnFailed(e.to_string()),
        })?;

        #[cfg(windows)]
        let job = crate::process_utils::assign_child_to_kill_on_close_job(&child);
        let pid = child.id();

        Ok(Self {
            child,
            pid,
            reaped: false,
            #[cfg(windows)]
            job,
        })
    }

    /// Take the child's stdout for streaming (once).
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// Take the child's stderr for streaming / diagnostics (once).
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// Take the child's stdin (only present when spawned with [`StdinMode::Piped`]).
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// Force-kill the whole process tree (best effort).
    pub fn kill_tree(&self) {
        #[cfg(windows)]
        crate::process_utils::kill_windows_tree(&self.job, self.pid);
        #[cfg(not(windows))]
        if let Some(pid) = self.pid {
            // SIGKILL the pgroup; kill_on_drop already covers the direct child,
            // this extends it to detached grandchildren. ESRCH (empty group) is
            // harmless and ignored.
            unsafe { killpg(pid as i32, SIGKILL) };
        }
    }

    /// Wait for the child to exit (no timeout, no cancel).
    pub async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        let status = self.child.wait().await;
        if status.is_ok() {
            self.reaped = true;
        }
        status
    }

    /// Write `data` to the child's stdin and close it (EOF), off-task so a large
    /// prompt can't deadlock against the caller draining stdout. No-op if stdin
    /// was not piped ([`StdinMode::Piped`]).
    pub fn write_stdin_and_close(&mut self, data: String) {
        if let Some(mut stdin) = self.child.stdin.take() {
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(data.as_bytes()).await;
                let _ = stdin.shutdown().await;
            });
        }
    }

    /// Race the child's exit against `timeout` and `cancel`. On either, the whole
    /// tree is killed and the corresponding outcome is returned; otherwise the
    /// natural exit status is returned. `cancel` is checked with `biased`
    /// priority so a pending cancel wins over a just-elapsed timeout.
    pub async fn wait_or_kill(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> std::io::Result<WaitOutcome> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.kill_tree();
                Ok(WaitOutcome::Cancelled)
            }
            res = tokio::time::timeout(timeout, self.child.wait()) => match res {
                Ok(Ok(status)) => {
                    // Child reaped: mark it so Drop won't killpg a possibly-recycled pid.
                    self.reaped = true;
                    Ok(WaitOutcome::Exited(status))
                }
                Ok(Err(e)) => Err(e),
                Err(_elapsed) => {
                    self.kill_tree();
                    Ok(WaitOutcome::TimedOut)
                }
            }
        }
    }
}

/// Drain BOTH of a child's pipes to completion (so a chatty stderr can't fill
/// its buffer and wedge the child) while racing cancel + timeout, then resolve
/// the exit status. Each stdout line is handed to `on_stdout_line`; stderr is
/// accumulated into a capped tail returned alongside the outcome.
///
/// Shared by the external CLI adapters. On cancel/timeout the tree is
/// killed and the corresponding outcome is returned immediately (the caller
/// decides what partial output to surface). `stdout`/`stderr` are taken from the
/// child; call before `wait`.
pub async fn drain_and_wait(
    child: &mut ManagedChild,
    timeout: Duration,
    cancel: &CancellationToken,
    mut on_stdout_line: impl FnMut(String),
) -> io::Result<(WaitOutcome, String)> {
    try_drain_and_wait(child, timeout, cancel, LineOverflow::Error, |line| {
        on_stdout_line(line);
        Ok(())
    })
    .await
}

#[derive(Clone, Copy)]
pub(super) enum LineOverflow {
    Error,
    Skip,
}

/// A fallible stdout handler can stop the child immediately on a protocol error.
pub(super) async fn try_drain_and_wait<F: FnMut(String) -> io::Result<()>>(
    child: &mut ManagedChild,
    timeout: Duration,
    cancel: &CancellationToken,
    line_overflow: LineOverflow,
    mut on_stdout_line: F,
) -> std::io::Result<(WaitOutcome, String)> {
    let mut out_lines = child.take_stdout().map(BufReader::new);
    let mut stderr = child.take_stderr();
    let mut out_line = PendingLine::default();
    let mut stderr_tail = Vec::new();
    let mut stdout_done = out_lines.is_none();
    let mut stderr_done = stderr.is_none();

    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    while !(stdout_done && stderr_done) {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                child.kill_tree();
                return Ok((WaitOutcome::Cancelled, decode_stderr_tail(&stderr_tail)));
            }
            _ = &mut deadline => {
                child.kill_tree();
                return Ok((WaitOutcome::TimedOut, decode_stderr_tail(&stderr_tail)));
            }
            line = next_line(&mut out_lines, &mut out_line, line_overflow), if !stdout_done => {
                match line.and_then(|line| {
                    if let Some(line) = line {
                        on_stdout_line(line)?;
                    } else {
                        stdout_done = true;
                    }
                    Ok(())
                }) {
                    Ok(()) => {}
                    Err(error) => {
                        child.kill_tree();
                        return Err(io::Error::new(error.kind(), format!("reading agent stdout: {error}")));
                    }
                }
            }
            read = read_stderr_chunk(&mut stderr, &mut stderr_tail), if !stderr_done => match read {
                Ok(true) => {}
                Ok(false) => stderr_done = true,
                Err(error) => {
                    tracing::debug!(%error, "could not read remaining external agent stderr");
                    stderr = None;
                    stderr_done = true;
                }
            },
        }
    }
    // Pipes closed → the process is exiting; reap with a short grace (not the
    // full timeout again) while still honoring cancel.
    let outcome = child
        .wait_or_kill(POST_DRAIN_GRACE, cancel)
        .await
        .map_err(|error| {
            child.kill_tree();
            io::Error::new(error.kind(), format!("waiting for agent exit: {error}"))
        })?;
    Ok((outcome, decode_stderr_tail(&stderr_tail)))
}

/// Keep pending bytes and the discard state outside the future so another
/// select branch can interrupt a partial read without losing the record boundary.
#[derive(Default)]
struct PendingLine {
    bytes: Vec<u8>,
    discarded_bytes: usize,
}

impl PendingLine {
    fn log_discarded_record(&mut self) {
        let bytes = std::mem::take(&mut self.discarded_bytes);
        if bytes != 0 {
            tracing::debug!(
                bytes,
                limit_bytes = MAX_PROTOCOL_BYTES,
                "skipped oversized external agent stdout record"
            );
        }
    }
}

async fn next_line<R: AsyncBufRead + Unpin>(
    reader: &mut Option<R>,
    pending: &mut PendingLine,
    overflow: LineOverflow,
) -> io::Result<Option<String>> {
    let Some(reader) = reader else {
        return Ok(None);
    };
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            pending.log_discarded_record();
            if pending.bytes.is_empty() {
                return Ok(None);
            }
            break;
        }
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let data_len = newline.unwrap_or(chunk.len());
        if pending.discarded_bytes != 0 {
            pending.discarded_bytes = pending.discarded_bytes.saturating_add(data_len);
        } else {
            if pending.bytes.len() + data_len <= MAX_PROTOCOL_BYTES {
                pending.bytes.extend_from_slice(&chunk[..data_len]);
            } else {
                match overflow {
                    LineOverflow::Error => return Err(output_too_large()),
                    LineOverflow::Skip => {
                        pending.discarded_bytes = pending.bytes.len() + data_len;
                        pending.bytes.clear();
                    }
                }
            }
        }
        reader.consume(data_len + usize::from(newline.is_some()));
        if newline.is_some() {
            if pending.discarded_bytes != 0 {
                pending.log_discarded_record();
                continue;
            }
            if pending.bytes.last() == Some(&b'\r') {
                pending.bytes.pop();
            }
            break;
        }
    }
    String::from_utf8(std::mem::take(&mut pending.bytes))
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Diagnostics may contain arbitrary bytes or progress updates without newlines.
/// Keep a rolling byte tail and decode once, so UTF-8 split across reads survives.
async fn read_stderr_chunk<R: AsyncRead + Unpin>(
    reader: &mut Option<R>,
    tail: &mut Vec<u8>,
) -> io::Result<bool> {
    let Some(reader) = reader else {
        return Ok(false);
    };
    let mut chunk = [0; 8192];
    let count = reader.read(&mut chunk).await?;
    let start = count.saturating_sub(STDERR_TAIL_CAP);
    let excess = (tail.len() + count).saturating_sub(STDERR_TAIL_CAP);
    tail.drain(..excess.min(tail.len()));
    tail.extend_from_slice(&chunk[start..count]);
    Ok(count != 0)
}

fn decode_stderr_tail(bytes: &[u8]) -> String {
    let decoded = String::from_utf8_lossy(bytes);
    let mut tail = String::with_capacity(decoded.len());
    for (index, line) in decoded.split('\n').enumerate() {
        if index != 0 {
            tail.push('\n');
        }
        // CRLF ends a line. A bare CR redraws that line from the beginning.
        if let Some(latest) = line.trim_end_matches('\r').rsplit('\r').next() {
            tail.push_str(latest);
        }
    }
    cap_stderr_tail(&mut tail);
    tail
}

/// Append a line to a capped stderr tail (keeping the LAST [`STDERR_TAIL_CAP`]
/// bytes, cut on a char boundary).
pub fn push_tail(tail: &mut String, line: &str) {
    tail.push_str(line);
    tail.push('\n');
    cap_stderr_tail(tail);
}

fn cap_stderr_tail(tail: &mut String) {
    if tail.len() > STDERR_TAIL_CAP {
        let mut idx = tail.len() - STDERR_TAIL_CAP;
        while idx < tail.len() && !tail.is_char_boundary(idx) {
            idx += 1;
        }
        *tail = tail.split_off(idx);
    }
}

/// RAII backstop: if the `ManagedChild` is dropped WITHOUT going through
/// cancel/timeout (e.g. the kernel drops the tool's execute future during a
/// shutdown/abort rather than firing the cancel token), reap the WHOLE tree.
/// `kill_on_drop` alone only reaps the direct child, orphaning the setsid-pgroup
/// grandchildren the driven agent spawned — exactly what this exists to prevent.
/// Best-effort and idempotent (killpg ESRCH / a closed job handle are ignored).
impl Drop for ManagedChild {
    fn drop(&mut self) {
        // Only reap the tree if the child was NOT already reaped by a completed
        // wait(): after reaping, the pid is freed and the OS may recycle its pgid,
        // so a `killpg` here could SIGKILL an unrelated group. On the un-reaped
        // drop path (future dropped without cancel/timeout), the pid is still ours
        // and killpg correctly reaps the setsid grandchildren `kill_on_drop` alone
        // would orphan. Best-effort and idempotent.
        if !self.reaped {
            self.kill_tree();
        }
    }
}

#[cfg(not(target_os = "windows"))]
extern "C" {
    fn killpg(pgid: i32, sig: i32) -> i32;
}
#[cfg(not(target_os = "windows"))]
const SIGKILL: i32 = 9;

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// npm on Windows leaves `codex`, `codex.cmd` and `codex.ps1` in one directory.
    #[test]
    fn a_program_is_the_file_that_can_be_started() {
        let root = tempfile::tempdir().unwrap();
        let [npm, native] = ["npm", "native"].map(|name| root.path().join(name));
        let place = |dir: &Path, name: &str| {
            std::fs::create_dir_all(dir).unwrap();
            let file = dir.join(name);
            std::fs::write(&file, "").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            file
        };
        let find = |dirs: &[&PathBuf], extensions| {
            find_in(
                dirs.iter().map(|dir| dir.to_path_buf()),
                "codex",
                extensions,
            )
        };

        let shell_script = place(&npm, "codex");
        assert_eq!(find(&[&npm], WINDOWS_EXTENSIONS), None);
        assert_eq!(find(&[&npm], &[""]), Some(shell_script));
        let batch = place(&npm, "codex.cmd");
        assert_eq!(find(&[&npm], WINDOWS_EXTENSIONS), Some(batch.clone()));
        // The order of PATH decides before the kind of file does.
        let exe = place(&native, "codex.exe");
        assert_eq!(find(&[&npm, &native], WINDOWS_EXTENSIONS), Some(batch));
        assert_eq!(
            find(&[&native, &npm], WINDOWS_EXTENSIONS),
            Some(exe.clone())
        );
        let beside = place(&native, "codex.cmd");
        assert_eq!(find(&[&native], WINDOWS_EXTENSIONS), Some(exe.clone()));
        std::fs::remove_file(exe).unwrap();
        assert_eq!(find(&[&native], WINDOWS_EXTENSIONS), Some(beside));
    }

    /// What an npm install puts on `PATH`, started by its bare name, with the
    /// arguments the adapters pass and the prompt on stdin.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_batch_file_on_path_starts_by_its_bare_name() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("npm bin");
        let cwd = root.path().join("a project");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        // The test binary itself stands behind the shim, as node does behind npm's.
        std::fs::write(
            bin.join("atomcode-test-agent.cmd"),
            format!(
                "@echo off\r\n\"{}\" --exact subagent::proc::unit_tests::behind_the_shim --nocapture --ignored -- %*\r\n",
                std::env::current_exe().unwrap().display()
            ),
        )
        .unwrap();
        std::fs::write(bin.join("atomcode-test-agent"), "#!/bin/sh\n").unwrap();
        let path = std::env::var_os("PATH").unwrap();
        std::env::set_var(
            "PATH",
            std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&path)))
                .unwrap(),
        );
        let args = [
            r#"model_reasoning_effort="high""#,
            r#"{"verbose":false}"#,
            "100%PATH% & echo no",
        ];
        let mut spec = ChildSpec::new("atomcode-test-agent", &cwd).args(args);
        spec.stdin = StdinMode::Piped;
        let child = ManagedChild::spawn(spec);
        std::env::set_var("PATH", path);
        let mut child = child.unwrap();
        child.write_stdin_and_close("the prompt".into());
        let mut lines = Vec::new();
        let (outcome, stderr) = drain_and_wait(
            &mut child,
            Duration::from_secs(60),
            &CancellationToken::new(),
            |line| lines.push(line),
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, WaitOutcome::Exited(status) if status.success()),
            "{outcome:?} {stderr}"
        );
        let said = lines.join("\n");
        for arg in args {
            assert!(said.contains(&format!("arg: {arg}\n")), "{arg}: {said}");
        }
        assert!(said.contains("stdin: the prompt"), "{said}");
        assert!(said.contains(r"\a project"), "{said}");

        let mut remote = ChildSpec::new(bin.join("atomcode-test-agent.cmd"), r"\\host\share");
        assert!(matches!(
            resolve_for_windows(&mut remote),
            Err(SubagentError::SpawnFailed(why)) if why.contains("drive letter")
        ));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "the other end of a_batch_file_on_path_starts_by_its_bare_name"]
    fn behind_the_shim() {
        println!("cwd: {}", std::env::current_dir().unwrap().display());
        for arg in std::env::args() {
            println!("arg: {arg}");
        }
        println!(
            "stdin: {}",
            std::io::read_to_string(std::io::stdin()).unwrap()
        );
    }

    #[tokio::test]
    async fn line_reader_distinguishes_invalid_output_and_eof() {
        let mut reader = Some(BufReader::new(&b"first\r\n\xff\nlast"[..]));
        let mut pending = PendingLine::default();
        assert_eq!(
            next_line(&mut reader, &mut pending, LineOverflow::Error)
                .await
                .unwrap()
                .as_deref(),
            Some("first")
        );
        let error = next_line(&mut reader, &mut pending, LineOverflow::Error)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            next_line(&mut reader, &mut pending, LineOverflow::Error)
                .await
                .unwrap()
                .as_deref(),
            Some("last")
        );
        assert!(next_line(&mut reader, &mut pending, LineOverflow::Error)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn line_reader_bounds_unterminated_records() {
        let bytes = vec![b'x'; MAX_PROTOCOL_BYTES + 1];
        let mut reader = Some(BufReader::new(bytes.as_slice()));
        let mut pending = PendingLine::default();
        let error = next_line(&mut reader, &mut pending, LineOverflow::Error)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("size limit"));
        assert!(pending.bytes.len() <= MAX_PROTOCOL_BYTES);
    }

    #[tokio::test]
    async fn line_reader_resumes_after_an_oversized_record() {
        let mut bytes = vec![b'x'; MAX_PROTOCOL_BYTES + 1];
        bytes.extend_from_slice(b"\nanswer\n");
        bytes.resize(bytes.len() + MAX_PROTOCOL_BYTES + 1, b'y');
        let mut reader = Some(BufReader::new(bytes.as_slice()));
        let mut pending = PendingLine::default();
        assert_eq!(
            next_line(&mut reader, &mut pending, LineOverflow::Skip)
                .await
                .unwrap()
                .as_deref(),
            Some("answer")
        );
        assert!(next_line(&mut reader, &mut pending, LineOverflow::Skip)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn stderr_accepts_gbk_bytes_alongside_utf8() {
        let mut reader = Some(&b"\xd6\xd0\xce\xc4: diagnostic\r\n"[..]);
        let mut tail = Vec::new();
        while read_stderr_chunk(&mut reader, &mut tail).await.unwrap() {}
        let tail = decode_stderr_tail(&tail);
        assert!(tail.contains('\u{fffd}'));
        assert!(tail.ends_with(": diagnostic\n"));
    }

    #[tokio::test]
    async fn stderr_drains_long_progress_and_keeps_the_last_diagnostic() {
        let mut bytes = b"start\r".to_vec();
        bytes.resize(MAX_PROTOCOL_BYTES * 2, b'x');
        bytes.extend_from_slice(b"\rprogress finished\nlast diagnostic");
        let mut reader = Some(bytes.as_slice());
        let mut tail = Vec::new();
        while read_stderr_chunk(&mut reader, &mut tail).await.unwrap() {
            assert!(tail.len() <= STDERR_TAIL_CAP);
        }
        let tail = decode_stderr_tail(&tail);
        assert_eq!(tail, "progress finished\nlast diagnostic");
    }

    #[test]
    fn stderr_normalizes_crlf_and_keeps_the_latest_progress_update() {
        let bytes = b"first\r\n10%\r50%\r100%\r\nerror\nlast update\r";
        assert_eq!(decode_stderr_tail(bytes), "first\n100%\nerror\nlast update");
    }

    #[test]
    fn push_tail_keeps_last_bytes_on_char_boundary() {
        let mut tail = String::new();
        for i in 0..1000 {
            push_tail(&mut tail, &format!("line-{i}-日本語"));
        }
        assert!(tail.len() <= STDERR_TAIL_CAP + 64);
        assert!(std::str::from_utf8(tail.as_bytes()).is_ok());
        assert!(tail.contains("line-999"), "most recent line survives");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    use tokio::io::{AsyncBufReadExt, BufReader};

    fn sh(script: &str) -> ChildSpec {
        ChildSpec::new("/bin/sh", std::env::temp_dir()).args(["-c", script])
    }

    #[tokio::test]
    async fn spawns_captures_stdout_and_exits_zero() {
        let mut child = ManagedChild::spawn(sh("echo hello-subagent")).unwrap();
        let stdout = child.take_stdout().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let first = lines.next_line().await.unwrap();
        assert_eq!(first.as_deref(), Some("hello-subagent"));
        let outcome = child
            .wait_or_kill(Duration::from_secs(5), &CancellationToken::new())
            .await
            .unwrap();
        match outcome {
            WaitOutcome::Exited(s) => assert!(s.success()),
            other => panic!("expected clean exit, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_binary_maps_to_binary_not_found() {
        let spec = ChildSpec::new("/nonexistent/atomcode-no-such-bin", std::env::temp_dir());
        match ManagedChild::spawn(spec) {
            Err(SubagentError::BinaryNotFound { binary }) => {
                assert!(binary.contains("atomcode-no-such-bin"))
            }
            Err(other) => panic!("expected BinaryNotFound, got {other:?}"),
            Ok(_) => panic!("expected spawn to fail for a missing binary"),
        }
    }

    #[tokio::test]
    async fn timeout_kills_a_long_running_child() {
        let mut child = ManagedChild::spawn(sh("sleep 30")).unwrap();
        let outcome = child
            .wait_or_kill(Duration::from_millis(150), &CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(outcome, WaitOutcome::TimedOut), "got {outcome:?}");
    }

    #[tokio::test]
    async fn cancel_kills_a_long_running_child() {
        let mut child = ManagedChild::spawn(sh("sleep 30")).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let outcome = child
            .wait_or_kill(Duration::from_secs(5), &cancel)
            .await
            .unwrap();
        assert!(matches!(outcome, WaitOutcome::Cancelled), "got {outcome:?}");
    }

    #[tokio::test]
    async fn kill_tree_reaps_detached_grandchild() {
        // The shell backgrounds a long sleep (grandchild), prints its PID, then
        // sleeps itself. setsid + killpg must reap the grandchild that a
        // direct-child kill would orphan.
        let mut child = ManagedChild::spawn(sh("sleep 60 & echo $!; sleep 60")).unwrap();
        let stdout = child.take_stdout().unwrap();
        let mut lines = BufReader::new(stdout).lines();
        let gpid: i32 = lines
            .next_line()
            .await
            .unwrap()
            .expect("grandchild pid line")
            .trim()
            .parse()
            .expect("pid parse");

        child.kill_tree();
        // Give the signal a moment to propagate.
        tokio::time::sleep(Duration::from_millis(300)).await;

        // kill(gpid, 0) → ESRCH once the grandchild is gone.
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let alive = unsafe { kill(gpid, 0) } == 0;
        assert!(
            !alive,
            "grandchild {gpid} should have been reaped by killpg"
        );
    }
}
