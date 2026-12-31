//! `bash_start` / `bash_poll` / `bash_kill` — a background job path for commands that would
//! exceed the foreground `bash` `timeout` ceiling. A job spawns detached, survives across
//! tool calls, and its output is collected incrementally. Supporting hosts observe
//! completion by default; polling remains available for collection and manual waiting.
//!
//! Command-running entry points (`bash_start`) are gated exactly like foreground `bash` —
//! see [`crate::tools::is_command_shell_tool`], which the workspace / credential / push-label
//! middlewares all key on, so a backgrounded command can't slip past them.
//!
//! ## Where the process actually runs
//! Through the same `shell` seam as the foreground tool ([`crate::world::Shell`]), so a
//! job started from a tree whose world is a container or a read-only sandbox runs *there*.
//! This is the reason the seam is a handle and not a `run()`: a job outlives the tool call
//! that started it, is drained incrementally by later calls, and is killed by a third — the
//! three things a collected result cannot do. Nothing in this file names a shell binary, a
//! pipe, a process group or a job object any more.
//!
//! ## Orphan-safety
//! Honors the same invariant as the foreground tool: the reader task OWNS the
//! [`crate::world::Process`] handle, and the local world's handle owns the platform reaper —
//! Unix `PgroupChild` (`killpg` on `Drop`) / Windows `JobHandle` (`KILL_ON_JOB_CLOSE` on
//! `Drop`, or when the OS closes the handle). The task lives in the global [`STORE`], so the
//! tree survives across tool calls; a graceful process exit drops the runtime → the task →
//! the handle → the reaper → the tree. Only an abrupt SIGKILL of atomcode itself can orphan
//! on Unix (pre-existing and inherent — the foreground tool has the same limit; Windows
//! self-reaps via the OS closing the job handle even then).

mod capture;

use super::{check_destructive_command, shell_always_grant_scope, LocalShell};
use crate::tools::{err, ok};
use crate::world::{Chunk, Exit, Process, Shell, SpawnOptions};
use async_trait::async_trait;
use atomcode_kernel::tool::{RiskLevel, Tool, ToolContext, ToolResult};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::instrument::WithSubscriber;

/// Per-job output is bounded so a chatty long-runner can't grow the process heap without
/// limit. Only the tail lives in memory. Hosts with an artifact store can
/// recover earlier bytes from a bounded spool when collecting a large job.
const MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// Upper bound on concurrent background jobs. Removal from [`STORE`] happens on the poll
/// that observes a terminal status, so a caller that starts jobs and never polls would grow
/// the map unbounded; this caps it (codex uses the same 64 for its exec sessions) and turns
/// the overflow into a clear, actionable error rather than a silent leak.
const MAX_BACKGROUND_JOBS: usize = 64;
/// Output a single completion notice carries.
const NOTICE_TAIL_CHARS: usize = 2000;

/// How long a finished job keeps its slot when nobody collects it and another job
/// needs one: long enough for its completion notice to have gone out.
const UNCOLLECTED_KEEP: Duration = Duration::from_secs(10 * 60);

/// How long a command moved here by a foreground timeout may go without writing
/// anything before it is stopped. Silence, not total runtime: a long build that
/// keeps printing is making progress. A job somebody asked for with `bash_start`
/// (a server, a watcher) has no such limit.
const TIMED_OUT_IDLE_LIMIT: Duration = Duration::from_secs(30 * 60);

const DEFAULT_POLL_WAIT_MS: u64 = 10_000;
/// A long bounded wait can collect a multi-minute build in one model round.
/// Both wait modes return on job exit or a status change. Only the output mode
/// also returns early on new output.
const MAX_POLL_WAIT_MS: u64 = 300_000;
static NEXT_POLL_WAIT_ID: AtomicU64 = AtomicU64::new(1);

/// After the tracked shell exits, how long its pipes get to close before the job counts as
/// having left something running. A grandchild that inherited stdout (`some-daemon &`)
/// keeps the pipe open after the shell itself exits; past this the job reports the shell's
/// exit, keeps reading what the grandchild writes, and stays killable until it is done.
/// 200ms matches `PgroupChild::terminate`'s grace.
const POST_EXIT_DRAIN_GRACE: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Running,
    /// Clean exit code, OR `128 + signal` when terminated by an EXTERNAL signal (shell
    /// convention) so a signaled job is distinguishable from a program that called `exit(0)`.
    Exited(i32),
    /// Stopped via `bash_kill`.
    Killed,
}

/// How a background job stands right now, in the words a person reads.
///
/// The public shape of [`Status`], which stays crate-private: the table's
/// own vocabulary is not the one a front end shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    /// Still going.
    Running,
    /// The command ended on its own; the code is the shell's own.
    ///
    /// **Or `128 + signal`** when an external signal ended it (the shell
    /// convention), so a signaled job is distinguishable from one that called
    /// `exit(0)`.
    Exited(i32),
    /// Stopped — through `bash_kill`.
    ///
    /// **Not through a drop.** A drop takes the job out of the table, so a
    /// dropped job is never seen in a list — there is no entry left to carry
    /// this state.
    Killed,
}

impl From<Status> for JobState {
    fn from(status: Status) -> Self {
        match status {
            Status::Running => JobState::Running,
            Status::Exited(code) => JobState::Exited(code),
            Status::Killed => JobState::Killed,
        }
    }
}

/// One background job, as the store holds it right now.
///
/// The store is the authority: a job that was collected is gone from it, and
/// a job nobody has collected yet is in it whatever the model did with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobInfo {
    pub job_id: String,
    /// The command as it was given, unchanged.
    pub command: String,
    pub state: JobState,
    /// When it started, in unix milliseconds.
    pub started_at_ms: u64,
    /// The shell exited but something it started still holds its output open.
    pub left_running: bool,
    /// The tail of what it wrote, decoded with its world's code page and
    /// stripped of terminal escapes. **Empty in a list row** — the list is an
    /// index, and [`job_detail`] is what decodes output.
    pub output_tail: String,
}

/// Whether the reader could signal the original process tree and remove the job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropOutcome {
    Dropped,
    /// No safe target was available. The drop leaves the entry in the store.
    Unreachable,
}

enum StopRequest {
    Kill,
    Drop(tokio::sync::oneshot::Sender<DropOutcome>),
}

impl StopRequest {
    fn complete(self, job_id: &str, signalled: bool) {
        if let Self::Drop(reply) = self {
            let outcome = if signalled {
                store().lock().unwrap().remove(job_id);
                DropOutcome::Dropped
            } else {
                DropOutcome::Unreachable
            };
            let _ = reply.send(outcome);
        }
    }
}

/// How much of a job's output a reader who asked about one job gets.
const DETAIL_TAIL_CHARS: usize = 4000;

/// The last `tail_chars` characters of `text`, on a character boundary.
fn tail_of(text: &str, tail_chars: usize) -> String {
    let count = text.chars().count();
    if count <= tail_chars {
        return text.to_owned();
    }
    text.chars().skip(count - tail_chars).collect()
}

/// The raw bytes worth decoding first for a `chars`-long tail: at most
/// `4 * chars + a little margin`, because UTF-8 spends at most 4 bytes per
/// character.
///
/// **A starting point, not the answer.** Terminal escapes are removed *after*
/// decoding, so a window full of them decodes to fewer characters than its
/// length suggests — and the answer would then be shorter than the tail it
/// promises. [`tail_text`] widens the window and tries again when that
/// happens, so the answer really is the last `chars` characters whenever the
/// retained output holds them.
fn tail_window_bytes(chars: usize) -> usize {
    chars.saturating_mul(4).saturating_add(64)
}

/// A window of a job's output.
#[derive(Clone)]
struct OutputWindow {
    bytes: Vec<u8>,
    /// Whether the job wrote something before them.
    cut: bool,
}

/// Decode output of a job and take the terminal escapes out of it. `cut` as in
/// [`OutputWindow::cut`].
fn decode_kept(world: &dyn Shell, bytes: &[u8], cut: bool) -> String {
    super::sanitize_terminal_output(&if cut {
        world.decode_piece(&[], bytes)
    } else {
        world.decode(bytes)
    })
}

/// Decode a window, without letting a cut leave its mark on the answer.
///
/// The window may start in the middle of a character — cut by the window
/// itself, or by the retention that keeps only the last bytes of a long
/// output — and a lossy decode says so with a replacement character at the
/// front.
///
/// **The bytes are not inspected: this layer does not know the code page.**
/// A world decodes in its own encoding (UTF-8, GBK, a OEM code page), and
/// the byte rules differ; reading them here would be reading UTF-8 into a
/// world that never promised UTF-8. So the only thing done here is the
/// conservative one: the replacement characters at the head are dropped.
///
/// They are the head, and only the head: what follows is the job's own
/// output, and a replacement character the job really wrote stays where it
/// was.
fn decode_window(world: &dyn Shell, window: &OutputWindow) -> String {
    let text = decode_kept(world, &window.bytes, window.cut);
    text.trim_start_matches('\u{FFFD}').to_owned()
}

/// The last `chars` characters of a job's output, decoded with its world's
/// code page and stripped of terminal escapes.
///
/// The window starts at [`tail_window_bytes`] and widens when the decoded
/// text comes out short — which happens when the window held escape sequences
/// rather than text. What is missing then was escape sequence, not words, so
/// widening is what puts the words back.
///
/// The bytes are copied a window at a time rather than all at once, so the
/// store's lock is held briefly even when the answer needs several rounds.
fn tail_text(world: &dyn Shell, first: &OutputWindow, job_id: &str, chars: usize) -> String {
    let mut window = (*first).clone();
    loop {
        let text = decode_window(world, &window);
        let tail = tail_of(&text, chars);
        if tail.chars().count() >= chars {
            return tail;
        }
        // Wider: ask the store again for a bigger window. **The job may be
        // gone by now** — a poll collected it — and then there is nothing more
        // to take, so the answer is what this window already holds.
        let Some(wider) = wider_window(job_id, window.bytes.len().saturating_mul(4)) else {
            return tail;
        };
        if wider.bytes.len() <= window.bytes.len() {
            // The window cannot grow: there is no more output to take, so
            // this is the whole tail the job produced.
            return tail;
        }
        window = wider;
    }
}

/// The window `keep` bytes wide, from the job's retained output.
fn wider_window(job_id: &str, keep: usize) -> Option<OutputWindow> {
    let guard = store().lock().unwrap();
    let job = guard.get(job_id)?;
    let output = job.shared.output.lock().unwrap();
    let raw = &output.tail;
    let start = raw.len().saturating_sub(keep);
    Some(OutputWindow {
        bytes: raw[start..].to_vec(),
        cut: output.total > raw.len() - start,
    })
}

/// Wall-clock now, in unix milliseconds — what a person reads as "when".
fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// The order the ids are given out in: `bg-7` came before `bg-10`, and the
/// table's own order has to say so (`HashMap` has none).
fn job_order(job_id: &str) -> u64 {
    job_id
        .strip_prefix("bg-")
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(u64::MAX)
}

/// Accumulated RAW output bytes as a bounded tail plus the ABSOLUTE count ever appended, so
/// a poll cursor keyed on the absolute offset survives front-drops. Decoding + terminal
/// sanitizing is deferred to `poll` (reusing the foreground pipeline), and raw bytes mean a
/// non-UTF8 (GBK/OEM) chunk is never mistaken for EOF the way a UTF-8 line reader would.
#[derive(Default)]
struct Buf {
    capture: Option<capture::Capture>,
    tail: Vec<u8>,
    total: usize,
}

impl Buf {
    fn append(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len());
        if let Some(capture) = &mut self.capture {
            capture.append(&self.tail, self.total, bytes);
        }
        // A single world chunk can itself be larger than the tail.
        let keep = MAX_OUTPUT_BYTES.saturating_sub(bytes.len());
        let discard = self.tail.len().saturating_sub(keep);
        self.tail.drain(..discard);
        self.tail
            .extend_from_slice(&bytes[bytes.len().saturating_sub(MAX_OUTPUT_BYTES)..]);
    }

    /// Raw bytes appended since absolute offset `delivered`; returns `(bytes, new_delivered,
    /// truncated)` where `truncated` means some undelivered bytes were dropped by the cap.
    fn since(&self, delivered: usize) -> (Vec<u8>, usize, bool) {
        if delivered >= self.total {
            return (Vec::new(), self.total, false);
        }
        let retained_start = self.total - self.tail.len();
        let (bytes, truncated) = if delivered >= retained_start {
            (self.tail[delivered - retained_start..].to_vec(), false)
        } else {
            (self.tail.clone(), true)
        };
        (bytes, self.total, truncated)
    }

    /// What is kept of the last bytes before `delivered`, enough to complete a
    /// character that [`Self::since`] begins in.
    fn before(&self, delivered: usize) -> Vec<u8> {
        let retained_start = self.total - self.tail.len();
        let end = delivered
            .saturating_sub(retained_start)
            .min(self.tail.len());
        self.tail[end.saturating_sub(3)..end].to_vec()
    }
}

struct Shared {
    /// Observed lifetime after the world returns a process handle, not CPU time.
    started_at: tokio::time::Instant,
    changed: tokio::sync::Notify,
    finished: std::sync::atomic::AtomicBool,
    /// Set just before `finished`.
    finished_at: OnceLock<tokio::time::Instant>,
    output: Mutex<Buf>,
    status: Mutex<Status>,
    /// Diagnostic facts survive incremental polling without retaining unbounded stderr.
    git_auth_failure: std::sync::atomic::AtomicBool,
    /// Do not mistake a folded signal code (128 + signal) for a normal failed exit.
    known_failed_exit: std::sync::atomic::AtomicBool,
    /// The shell has exited but something it started still holds its output open. The
    /// job stays in the store — and `bash_kill` can still reach the tree — until it is gone.
    left_running: std::sync::atomic::AtomicBool,
    /// When the job last wrote something, or started.
    last_output: Mutex<tokio::time::Instant>,
    /// Stopped by [`TIMED_OUT_IDLE_LIMIT`], which nobody asked for: the notice
    /// and the poll say so, unlike a `bash_kill` the model already knows about.
    stopped_idle: std::sync::atomic::AtomicBool,
    /// The reader is winding down: it has stopped taking kills and will not
    /// take any more.
    ///
    /// Set under the store lock, together with the drain of the kill queue —
    /// so a drop either reaches a reader that will still take its kill, or
    /// sees this and knows not to send one. Without it there is a window
    /// between the reader's last look at the queue and its end, and a kill
    /// sent into it is dropped with the reader.
    closing: std::sync::atomic::AtomicBool,
}

impl Shared {
    fn new(started_at: tokio::time::Instant, early: EarlyOutput) -> (Self, AuthScan) {
        let EarlyOutput { output, auth } = early;
        let shared = Self {
            started_at,
            changed: tokio::sync::Notify::new(),
            finished: std::sync::atomic::AtomicBool::new(false),
            finished_at: OnceLock::new(),
            output: Mutex::new(output),
            status: Mutex::new(Status::Running),
            git_auth_failure: std::sync::atomic::AtomicBool::new(auth.found),
            known_failed_exit: std::sync::atomic::AtomicBool::new(false),
            left_running: std::sync::atomic::AtomicBool::new(false),
            last_output: Mutex::new(tokio::time::Instant::now()),
            stopped_idle: std::sync::atomic::AtomicBool::new(false),
            closing: std::sync::atomic::AtomicBool::new(false),
        };
        (shared, auth)
    }

    fn left_running(&self) -> bool {
        self.left_running.load(Ordering::Acquire)
    }

    fn stopped_idle(&self) -> bool {
        self.stopped_idle.load(Ordering::Acquire)
    }
}

/// Looks for a Git authentication failure on stderr. Retains only a small
/// overlapping window for a message split across chunks; once matched, only the
/// fact, even if later output evicts the message.
#[derive(Default)]
struct AuthScan {
    stderr_tail: Vec<u8>,
    found: bool,
}

impl AuthScan {
    fn push(&mut self, chunk: &Chunk, world: &dyn Shell) {
        const DIAGNOSTIC_WINDOW: usize = 8 * 1024;
        let Chunk::Stderr(bytes) = chunk else { return };
        if self.found {
            return;
        }
        for part in bytes.chunks(DIAGNOSTIC_WINDOW / 2) {
            self.stderr_tail.extend_from_slice(part);
            let decoded = super::sanitize_terminal_output(&world.decode(&self.stderr_tail));
            if super::is_git_auth_failure(&decoded) {
                self.found = true;
                self.stderr_tail.clear();
                return;
            }
            if self.stderr_tail.len() > DIAGNOSTIC_WINDOW {
                self.stderr_tail
                    .drain(..self.stderr_tail.len() - DIAGNOSTIC_WINDOW);
            }
        }
    }
}

/// What a command wrote while the foreground tool was still reading it, kept in
/// arrival order so that [`adopt`] loses none of it: the output has one reader,
/// and what the foreground read never comes back.
#[derive(Default)]
pub(super) struct EarlyOutput {
    output: Buf,
    auth: AuthScan,
}

impl EarlyOutput {
    pub(super) fn with_store(store: Option<Arc<crate::tools::ArtifactStore>>) -> Self {
        let mut early = Self::default();
        early.output.capture = store.map(capture::Capture::new);
        early
    }

    pub(super) fn push(&mut self, chunk: &Chunk, world: &dyn Shell) {
        self.auth.push(chunk, world);
        self.output.append(chunk.bytes());
    }

    /// The end of it, as a person would read it.
    pub(super) fn tail(&self, world: &dyn Shell, max_chars: usize) -> String {
        let text = super::sanitize_terminal_output(&world.decode(&self.output.tail));
        tail_of(&text, max_chars)
    }
}

struct Job {
    command: String,
    /// Pending presentation note, consumed by the first poll rather than repeated.
    exit_status_note: bool,
    shared: Arc<Shared>,
    /// Absolute byte offset already returned by a previous `poll`.
    delivered: usize,
    kill: tokio::sync::mpsc::UnboundedSender<StopRequest>,
    /// The world the job was started in — `poll` decodes with *its* code page,
    /// not this machine's.
    world: Arc<dyn Shell>,
    /// When it was started, in unix milliseconds — what a person reads as
    /// "since". The [`Shared`] timestamp is a monotonic instant, which is the
    /// right clock for measuring and the wrong one for showing.
    started_at_ms: u64,
}

static STORE: OnceLock<Mutex<HashMap<String, Job>>> = OnceLock::new();
static COUNTER: AtomicU64 = AtomicU64::new(1);

fn store() -> &'static Mutex<HashMap<String, Job>> {
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_id() -> String {
    format!("bg-{}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The result of a `poll`: incremental (decoded + sanitized) text plus the status at read.
pub(crate) struct PollResult {
    range: std::ops::Range<usize>,
    archive: Option<(capture::Snapshot, Arc<dyn Shell>)>,
    pub(crate) text: String,
    pub(crate) truncated: bool,
    pub(crate) status: Status,
    /// The shell exited but what it started is still running (see [`Shared`]).
    pub(crate) left_running: bool,
    pub(crate) exit_status_note: bool,
    pub(crate) stopped_idle: bool,
}

/// Full job termination, after inherited output pipes have closed. Observing
/// does not consume incremental output or remove the job from the poll store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundCompletion {
    pub job_id: String,
    pub exit_code: Option<i32>,
    pub killed: bool,
    /// Killed for writing nothing for too long, not because somebody asked.
    pub stopped_idle: bool,
}

impl BackgroundCompletion {
    /// Build a bounded, non-consuming notice only while output remains collectable.
    /// A terminal poll removes the job, suppressing a redundant model wakeup.
    pub fn notification(&self) -> Option<String> {
        self.notification_within(NOTICE_TAIL_CHARS)
    }

    /// [`Self::notification`] with at most `tail_chars` of output, for a notice
    /// that shares one wakeup with others.
    pub fn notification_within(&self, tail_chars: usize) -> Option<String> {
        let (world, raw, cut) = {
            let guard = store().lock().unwrap();
            let job = guard.get(&self.job_id)?;
            let output = job.shared.output.lock().unwrap();
            let cut = output.total > output.tail.len();
            (Arc::clone(&job.world), output.tail.clone(), cut)
        };
        let text = decode_kept(world.as_ref(), &raw, cut);
        let tail: String = text
            .chars()
            .rev()
            .take(tail_chars)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let idle = if self.stopped_idle {
            format!(" {}", idle_stop_note())
        } else {
            String::new()
        };
        Some(format!(
            "Background job {} has finished (exit code: {:?}, killed: {}).{idle} Captured output tail (up to {} characters):\n{}\nUse bash_poll with job_id {:?} to collect remaining output. This is a process completion notification, not proof that the task succeeded.",
            self.job_id, self.exit_code, self.killed, tail_chars, tail, self.job_id,
        ))
    }
}

/// Subscribe synchronously, before a poll can collect and remove this job.
/// Dropping the future only stops observation; it never kills the process.
pub fn observe_completion(
    job_id: &str,
) -> Option<futures::future::BoxFuture<'static, BackgroundCompletion>> {
    let shared = store().lock().unwrap().get(job_id)?.shared.clone();
    let job_id = job_id.to_owned();
    Some(Box::pin(async move {
        loop {
            let notified = shared.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if shared.finished.load(Ordering::Acquire) {
                let status = shared.status.lock().unwrap().clone();
                return BackgroundCompletion {
                    job_id,
                    exit_code: match status {
                        Status::Exited(code) => Some(code),
                        _ => None,
                    },
                    killed: status == Status::Killed,
                    stopped_idle: shared.stopped_idle(),
                };
            }
            notified.await;
        }
    }))
}

/// Whether a job's process has ended, without consuming anything. `None` once it
/// was collected or dropped.
pub fn job_finished(job_id: &str) -> Option<bool> {
    let jobs = store().lock().unwrap();
    Some(jobs.get(job_id)?.shared.finished.load(Ordering::Acquire))
}

fn idle_stop_note() -> String {
    format!(
        "It was stopped because it wrote nothing for {} minutes.",
        TIMED_OUT_IDLE_LIMIT.as_secs() / 60
    )
}

/// The start of every receipt that hands out a job id, `bash_start`'s and a
/// timed-out `bash`'s alike. Parsed back by [`started_job`].
fn receipt_head(id: &str) -> String {
    format!("Started background job {id}. Collect output with bash_poll ")
}

/// The job a tool result says is running in the background, if it says so.
///
/// Only the head of the text counts: what follows may be the command's own output.
/// A `bash` result that names a job is a command that has NOT finished, whatever
/// `is_error` says, so whoever treats a `bash` success as completion asks here first.
pub fn started_job(output: &str) -> Option<&str> {
    let (id, _) = output
        .strip_prefix("Started background job ")?
        .split_once(". Collect output with bash_poll ")?;
    (!id.is_empty() && !id.chars().any(char::is_whitespace)).then_some(id)
}

/// What a `bash_poll` result says about its job. See [`polled_status`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolledStatus {
    Running,
    Exited(i32),
    Killed,
}

/// The status a `bash_poll` result reports, and the command's own output above
/// it. `None` when the text carries no status line.
///
/// `is_error` is about the poll, not the job: a command that exited 1 is a
/// successful poll, so whoever shows how the *command* went asks here.
pub fn polled_status(output: &str) -> Option<(PolledStatus, &str)> {
    // The last one: the command may have printed a line of the same shape, and
    // an execution note may follow ours (see `exit_diagnostic`).
    let start = output
        .rmatch_indices("status: ")
        .map(|(at, _)| at)
        .find(|at| *at == 0 || output.as_bytes()[at - 1] == b'\n')?;
    let (body, said) = output.split_at(start);
    let said = said.lines().next()?.strip_prefix("status: ")?;
    let status = if said.contains("still running") || said == "running" {
        PolledStatus::Running
    } else if said == "killed" {
        PolledStatus::Killed
    } else {
        let code = said.strip_prefix("exited (code ")?.strip_suffix(')')?;
        PolledStatus::Exited(code.parse().ok()?)
    };
    Some((status, body))
}

/// Make room if ended jobs hold it, then say whether another job fits.
fn check_capacity() -> Result<(), String> {
    let mut jobs = store().lock().unwrap();
    if jobs.len() >= MAX_BACKGROUND_JOBS {
        // A stopped job may never be polled after termination, so reclaim
        // its output under pressure to make room for new work.
        jobs.retain(|_, job| {
            !(job.shared.finished.load(Ordering::Acquire)
                && *job.shared.status.lock().unwrap() == Status::Killed)
        });
    }
    if jobs.len() >= MAX_BACKGROUND_JOBS {
        // Nor may one that ended by itself. The one that has waited longest goes,
        // its output with it; the rest can still be read.
        let oldest = jobs
            .iter()
            .filter(|(_, job)| job.shared.finished.load(Ordering::Acquire))
            .filter_map(|(id, job)| Some((*job.shared.finished_at.get()?, id)))
            .min()
            .filter(|(at, _)| at.elapsed() >= UNCOLLECTED_KEEP)
            .map(|(_, id)| id.clone());
        if let Some(id) = oldest {
            jobs.remove(&id);
        }
    }
    if jobs.len() >= MAX_BACKGROUND_JOBS {
        return Err(format!(
            "too many background jobs (limit {MAX_BACKGROUND_JOBS}); poll or kill \
             existing ones before starting more."
        ));
    }
    Ok(())
}

#[cfg(test)]
async fn start(world: &Arc<dyn Shell>, command: &str, ctx: &ToolContext) -> Result<String, String> {
    start_with_store(world, command, ctx, None).await
}

/// Spawn `command` in `world`, register it, and return its job id. The world is what
/// makes a backgrounded command behave identically to a foreground one — same shell
/// selection, non-interactive env, UTF-8 locale and tty-detach — because it is the same
/// `spawn`; this function just doesn't await it.
async fn start_with_store(
    world: &Arc<dyn Shell>,
    command: &str,
    ctx: &ToolContext,
    artifacts: Option<Arc<crate::tools::ArtifactStore>>,
) -> Result<String, String> {
    // Bound the store BEFORE spawning so a runaway starter can't grow it (or leak processes)
    // without limit; the lock is not held across the await-y spawn below.
    check_capacity().map_err(|reason| format!("bash_start: {reason}"))?;

    let options = SpawnOptions {
        cwd: Some(ctx.working_dir.clone()),
        env: Vec::new(),
    };
    let spawn_started = tokio::time::Instant::now();
    let process = world.spawn(command, &options).await.map_err(|e| {
        tracing::info!(
            pid = std::process::id(),
            spawn_ms = spawn_started.elapsed().as_millis() as u64,
            outcome = if matches!(&e, crate::world::SpawnError::Unsupported(_)) {
                "unsupported"
            } else {
                "failed"
            },
            "background_job_start_failed"
        );
        match e {
            crate::world::SpawnError::Unsupported(reason) => reason,
            crate::world::SpawnError::Failed(reason) => format!("bash_start: {reason}"),
        }
    })?;

    let started_at = tokio::time::Instant::now();
    let id = register(
        process,
        world,
        command,
        EarlyOutput::with_store(artifacts),
        started_at,
        unix_millis(),
        None,
    );
    tracing::info!(
        pid = std::process::id(),
        job_id = id.as_str(),
        spawn_ms = (started_at - spawn_started).as_millis() as u64,
        "background_job_started"
    );
    Ok(id)
}

/// Keep a command the foreground tool stopped waiting for: the SAME process, now a
/// job like any other, with what it already wrote. Returns the id and the last
/// `tail_chars` of that output; when that is all of it, it counts as delivered and
/// the first poll does not repeat it.
///
/// Synchronous on purpose: between the timeout and the job being in the store there
/// is no point at which a cancel could land and leave the process with no owner.
/// The caller still owns the process when this refuses.
pub(super) fn adopt(
    process: &Arc<dyn Process>,
    world: &Arc<dyn Shell>,
    command: &str,
    early: EarlyOutput,
    started_at: tokio::time::Instant,
    started_at_ms: u64,
    tail_chars: usize,
) -> Result<(String, String), String> {
    check_capacity()?;
    let total = early.output.total;
    let cut = total > early.output.tail.len();
    let text = decode_kept(world.as_ref(), &early.output.tail, cut);
    let tail = tail_of(&text, tail_chars);
    let whole = total == early.output.tail.len() && tail.len() == text.len();
    let id = register(
        Arc::clone(process),
        world,
        command,
        early,
        started_at,
        started_at_ms,
        Some(TIMED_OUT_IDLE_LIMIT),
    );
    if whole {
        if let Some(job) = store().lock().unwrap().get_mut(&id) {
            job.delivered = total;
        }
    }
    tracing::info!(
        pid = std::process::id(),
        job_id = id.as_str(),
        foreground_ms = started_at.elapsed().as_millis() as u64,
        "background_job_adopted_after_timeout"
    );
    Ok((id, tail))
}

/// The receipt for [`adopt`]. Not an error and not a completion. It opens like
/// `bash_start`'s so one parser covers both, and says that the command is still
/// going: a model that takes a timeout for a dead command runs it a second time.
pub(super) fn adopted_receipt(id: &str, secs: u64, tail: &str) -> String {
    let mut text = format!(
        "{}{{\"job_id\":\"{id}\"}} once it has finished; wait for it the way this host's \
         background completion policy says. This is the command you just ran: it was still \
         running after {secs}s, so it was moved to the background, not stopped. Reaching the \
         timeout does not mean it hung: it goes on undisturbed, and has not finished or \
         succeeded yet. Do NOT run it again. If it is a server or watcher that never ends by \
         itself, use it and do not wait for it to finish. Stop it with bash_kill \
         {{\"job_id\":\"{id}\"}} only if it is no longer wanted, or polls show no progress.",
        receipt_head(id)
    );
    if tail.trim().is_empty() {
        text.push_str("\nNo output so far.");
    } else {
        text.push_str("\nOutput so far (its end, if long):\n");
        text.push_str(tail);
    }
    text
}

pub(super) fn now_unix_millis() -> u64 {
    unix_millis()
}

/// Put a running process in the store and give it its reader.
fn register(
    process: Arc<dyn Process>,
    world: &Arc<dyn Shell>,
    command: &str,
    early: EarlyOutput,
    started_at: tokio::time::Instant,
    started_at_ms: u64,
    idle_limit: Option<Duration>,
) -> String {
    let id = next_id();
    let (shared, auth) = Shared::new(started_at, early);
    let shared = Arc::new(shared);
    let (kill_tx, kill_rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(
        reader_task(
            process,
            Arc::clone(&shared),
            kill_rx,
            Arc::clone(world),
            id.clone(),
            auth,
            idle_limit,
        )
        .with_current_subscriber(),
    );
    store().lock().unwrap().insert(
        id.clone(),
        Job {
            command: command.to_string(),
            exit_status_note: super::exit_diagnostic::may_mask_status(command),
            shared,
            delivered: 0,
            kill: kill_tx,
            world: Arc::clone(world),
            started_at_ms,
        },
    );
    id
}

#[cfg(test)]
fn poll(job_id: &str) -> Result<PollResult, String> {
    let mut result = snapshot_poll(job_id, None)?;
    assert!(result.commit(job_id));
    Ok(result)
}

impl PollResult {
    /// Run disk reads, terminal cleanup, hashing and publication away from
    /// the async workers that are also responsible for draining other jobs.
    async fn publish(
        &mut self,
        preview: Option<&crate::tools::ArtifactMiddleware>,
        lines: Option<usize>,
        status: &str,
    ) -> Option<Result<String, &'static str>> {
        let (snapshot, world) = self.archive.take()?;
        let store = preview?.store.clone();
        let increment = self.text.clone();
        let status = status.to_owned();
        let publish = tokio::task::spawn_blocking(move || {
            let (bytes, scope) = snapshot.read()?;
            let full = super::sanitize_terminal_output(&world.decode(&bytes));
            let preview = crate::tools::ArtifactMiddleware::new(store);
            Ok(preview.background_preview(&full, &increment, scope, lines, &status))
        });
        Some(
            publish
                .await
                .unwrap_or(Err("could not publish the background capture")),
        )
    }

    /// Publishing a large capture may be cancelled. Only advance the cursor
    /// and reap a finished job once the caller has a result ready to return.
    /// If another poll won the race, take a fresh snapshot instead of
    /// returning an already consumed increment or rewinding the cursor.
    fn commit(&mut self, job_id: &str) -> bool {
        let mut guard = store().lock().unwrap();
        let Some(job) = guard.get_mut(job_id) else {
            return false;
        };
        if job.delivered != self.range.start {
            return false;
        }
        job.delivered = self.range.end;
        self.exit_status_note = std::mem::take(&mut job.exit_status_note);
        if !matches!(self.status, Status::Running) && !self.left_running {
            guard.remove(job_id);
        }
        true
    }
}

/// Snapshot one increment. Do not hold registry/output locks across decoding,
/// file reads, hashing, or publication.
fn snapshot_poll(
    job_id: &str,
    preview: Option<&crate::tools::ArtifactMiddleware>,
) -> Result<PollResult, String> {
    let guard = store().lock().unwrap();
    let job = guard.get(job_id).ok_or_else(|| {
        format!(
            "bash_poll: no background job '{job_id}' (already finished-and-collected, dropped, or never started)"
        )
    })?;
    // Observe termination before taking the output snapshot. Otherwise the
    // pump could append and finish between the snapshot and job removal.
    let status = job.shared.status.lock().unwrap().clone();
    let left_running = job.shared.left_running();
    let terminal = !matches!(status, Status::Running) && !left_running;
    let output = job.shared.output.lock().unwrap();
    let (raw, new_delivered, truncated) = output.since(job.delivered);
    let before = output.before(job.delivered);
    let snapshot = if terminal || truncated {
        preview.and_then(|p| {
            output
                .capture
                .as_ref()?
                .snapshot(p, job.delivered, &output, terminal)
        })
    } else {
        None
    };
    drop(output);
    let range = job.delivered..new_delivered;
    let stopped_idle = job.shared.stopped_idle() && status == Status::Killed;
    let world = Arc::clone(&job.world);
    let diagnostic_code = match status {
        Status::Exited(code)
            if !left_running && job.shared.known_failed_exit.load(Ordering::Acquire) =>
        {
            Some(code)
        }
        _ => None,
    };
    let auth_failure = job.shared.git_auth_failure.load(Ordering::Acquire);
    drop(guard);
    // The world decodes (non-UTF8/GBK/UTF-16 is *its* code page); the ANSI/CSI strip is
    // ours, so a color- or cursor-emitting long-runner doesn't flood the model with escapes.
    let mut text = super::sanitize_terminal_output(&if range.start == 0 && !truncated {
        world.decode(&raw)
    } else {
        world.decode_piece(&before, &raw)
    });
    super::append_git_auth_hint(&mut text, diagnostic_code, auth_failure);
    Ok(PollResult {
        range,
        archive: snapshot.map(|snapshot| (snapshot, world)),
        text,
        truncated,
        status,
        left_running,
        exit_status_note: false,
        stopped_idle,
    })
}

/// Wait without consuming output or holding the job store lock. The existing reader
/// remains the only process owner; cancelling this wait leaves the job available.
async fn wait_for_poll(
    job_id: &str,
    wait_ms: u64,
    wait_until: PollWaitUntil,
    ctx: &ToolContext,
) -> Result<(), String> {
    let wait_started = tokio::time::Instant::now();
    let (shared, delivered) = {
        let guard = store().lock().unwrap();
        let job = guard.get(job_id).ok_or_else(|| {
            format!(
                "bash_poll: no background job '{job_id}' (already finished-and-collected, dropped, or never started)"
            )
        })?;
        (Arc::clone(&job.shared), job.delivered)
    };
    // Construct only after looking up an internal job id: arbitrary caller input
    // from an invalid id must not be copied into diagnostic logs.
    let wait_id = NEXT_POLL_WAIT_ID.fetch_add(1, Ordering::Relaxed);
    let mut timing = PollWaitTiming {
        wait_id,
        job_id,
        started_at: wait_started,
        requested_wait_ms: wait_ms,
        outcome: "abandoned",
    };
    tracing::info!(
        pid = std::process::id(),
        wait_id,
        job_id,
        requested_wait_ms = wait_ms,
        effective_wait_ms = wait_ms.min(MAX_POLL_WAIT_MS),
        "background_poll_wait_started"
    );
    let initial_status = shared.status.lock().unwrap().clone();
    let initial_left_running = shared.left_running();
    let deadline =
        tokio::time::Instant::now() + Duration::from_millis(wait_ms.min(MAX_POLL_WAIT_MS));
    loop {
        // Register BEFORE inspecting state so an output/exit racing this check
        // cannot be missed. Notifications are hints; state is authoritative.
        let changed = shared.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if ctx.cancel.is_cancelled() {
            timing.outcome = "cancelled";
            return Err("bash_poll: wait cancelled; the job was not stopped and its output remains available.".into());
        }
        let has_output = shared.output.lock().unwrap().total > delivered;
        let status = shared.status.lock().unwrap().clone();
        let left_running = shared.left_running();
        if (has_output && matches!(wait_until, PollWaitUntil::Output))
            || (!matches!(status, Status::Running) && !left_running)
            || status != initial_status
            || left_running != initial_left_running
        {
            timing.outcome = if has_output && matches!(wait_until, PollWaitUntil::Output) {
                "output"
            } else if !matches!(status, Status::Running) && !left_running {
                "finished"
            } else {
                "status_changed"
            };
            return Ok(());
        }
        tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => {
                timing.outcome = "cancelled";
                return Err("bash_poll: wait cancelled; the job was not stopped and its output remains available.".into());
            }
            _ = tokio::time::sleep_until(deadline) => {
                timing.outcome = "deadline";
                return Ok(());
            }
            _ = &mut changed => {}
        }
    }
}

/// Observability only. Dropping a caller's wait never owns or stops its process.
struct PollWaitTiming<'a> {
    wait_id: u64,
    job_id: &'a str,
    started_at: tokio::time::Instant,
    requested_wait_ms: u64,
    outcome: &'static str,
}

impl Drop for PollWaitTiming<'_> {
    fn drop(&mut self) {
        tracing::info!(
            pid = std::process::id(),
            wait_id = self.wait_id,
            job_id = self.job_id,
            requested_wait_ms = self.requested_wait_ms,
            effective_wait_ms = self.requested_wait_ms.min(MAX_POLL_WAIT_MS),
            waited_ms = self.started_at.elapsed().as_millis() as u64,
            outcome = self.outcome,
            "background_poll_wait_finished"
        );
    }
}

/// Ask the job's reader to signal its process tree. The next poll reports
/// the shell's outcome and collects any remaining output.
pub(crate) fn kill(job_id: &str) -> Result<String, String> {
    let guard = store().lock().unwrap();
    let Some(job) = guard.get(job_id) else {
        return Err(format!("bash_kill: no background job '{job_id}'"));
    };
    if job.shared.closing.load(Ordering::Acquire) || job.kill.send(StopRequest::Kill).is_err() {
        let status = job.shared.status.lock().unwrap().clone();
        return Ok(format!(
            "Background job {job_id} (`{}`) could not be signalled ({}). Poll it to collect its output.",
            job.command,
            status_line(&status).trim_start_matches("status: ")
        ));
    }
    Ok(format!(
        "Requested a stop for background job {job_id} (`{}`). Poll it to check its status and collect output.",
        job.command
    ))
}

/// The jobs in the store right now, oldest id first.
///
/// **The store is the authority.** A job that `bash_poll` collected is gone
/// from it — the model took its output and there is nothing left to show. A
/// job nobody collected is in it whatever the model did with it, including a
/// job it was told to stop and never polled again.
///
/// The store is process-wide and knows no owner: a job started by a
/// background *session* is in it too, next to the foreground's. That is the
/// table's own truth, not a guess about who started what.
///
/// **No output.** The list is an index: [`job_detail`] is the only thing that
/// decodes a job's output, so listing N jobs never touches their tails.
pub fn list_jobs() -> Vec<JobInfo> {
    // The store lock is the one every start/poll/kill waits on, so it is held
    // for exactly what the answer needs and nothing else — no output is read
    // here at all.
    let mut jobs: Vec<JobInfo> = {
        let guard = store().lock().unwrap();
        guard
            .iter()
            .map(|(job_id, job)| JobInfo {
                job_id: job_id.clone(),
                command: job.command.clone(),
                state: job.shared.status.lock().unwrap().clone().into(),
                started_at_ms: job.started_at_ms,
                left_running: job.shared.left_running(),
                output_tail: String::new(),
            })
            .collect()
    };
    // The table is a hash map, which has no order of its own; the ids are
    // handed out in sequence, so the sequence is the order.
    jobs.sort_by_key(|job| job_order(&job.job_id));
    jobs
}

/// One job, with its output.
pub fn job_detail(job_id: &str) -> Option<JobInfo> {
    // **One lock, one answer.** The metadata and the first output window are
    // taken together: a poll can collect the job between two locks, and then
    // the second read would find nothing while the first had already found
    // the job — "there is a job, and it has no output", which is neither
    // true nor useful. A later, wider window is a separate read, and there
    // the job being gone is simply the end of the answer.
    let (command, state, started_at_ms, left_running, world, first) = {
        let guard = store().lock().unwrap();
        let job = guard.get(job_id)?;
        // Bind before the block ends: the tuple holds temporaries (the status
        // and output guards), and as a tail expression they would outlive
        // `guard`.
        let taken = (
            job.command.clone(),
            job.shared.status.lock().unwrap().clone().into(),
            job.started_at_ms,
            job.shared.left_running(),
            Arc::clone(&job.world),
            {
                let output = job.shared.output.lock().unwrap();
                let raw = &output.tail;
                let start = raw
                    .len()
                    .saturating_sub(tail_window_bytes(DETAIL_TAIL_CHARS));
                OutputWindow {
                    bytes: raw[start..].to_vec(),
                    cut: output.total > raw.len() - start,
                }
            },
        );
        taken
    };
    Some(JobInfo {
        job_id: job_id.to_owned(),
        command,
        state,
        started_at_ms,
        left_running,
        output_tail: tail_text(world.as_ref(), &first, job_id, DETAIL_TAIL_CHARS),
    })
}

/// Signal the original process tree and remove its entry after the reader
/// confirms delivery. A refused stop leaves the original command and output
/// available, since the shell may have left descendants running without pipes.
pub async fn drop_job(job_id: &str) -> Option<DropOutcome> {
    let (reply, result) = tokio::sync::oneshot::channel();
    {
        let guard = store().lock().unwrap();
        let job = guard.get(job_id)?;
        if job.shared.closing.load(Ordering::Acquire)
            || job.kill.send(StopRequest::Drop(reply)).is_err()
        {
            return Some(DropOutcome::Unreachable);
        }
    }
    Some(result.await.unwrap_or(DropOutcome::Unreachable))
}

/// Drain the process's output into `shared` until its pipes close. Arrival order across
/// both pipes is whatever the world hands back — the same interleaving the old two-pipe
/// `select!` produced.
async fn pump(
    process: Arc<dyn Process>,
    shared: Arc<Shared>,
    world: Arc<dyn Shell>,
    mut auth: AuthScan,
) {
    while let Some(chunk) = process.next_chunk().await {
        auth.push(&chunk, &*world);
        if auth.found {
            shared.git_auth_failure.store(true, Ordering::Release);
        }
        *shared.last_output.lock().unwrap() = tokio::time::Instant::now();
        shared.output.lock().unwrap().append(chunk.bytes());
        shared.changed.notify_waiters();
    }
}

/// Map how a process ended to an exit code, using the `128 + signal` shell convention when
/// it was terminated by a signal (so an OOM-kill reads as `137`, not a misleading `-1`).
fn exit_code_of(exit: Result<Exit, String>) -> i32 {
    exit.map(|e| e.code_or_signal()).unwrap_or(-1)
}

fn set_status(shared: &Shared, killed: bool, code: i32) {
    *shared.status.lock().unwrap() = if killed {
        Status::Killed
    } else {
        Status::Exited(code)
    };
    shared.changed.notify_waiters();
}

/// Owns the process for its whole life: pumps output, answers a kill, reaps on exit.
///
/// `kill` and `wait` are both `&self` on the handle, which is what lets one `select!` arm
/// kill while the other is waiting — the borrow the two old per-platform readers had to
/// arrange by copying the pgid / job handle out beforehand.
async fn reader_task(
    process: Arc<dyn Process>,
    shared: Arc<Shared>,
    mut kill_rx: UnboundedReceiver<StopRequest>,
    world: Arc<dyn Shell>,
    job_id: String,
    auth: AuthScan,
    idle_limit: Option<Duration>,
) {
    let mut pump = tokio::spawn(pump(Arc::clone(&process), Arc::clone(&shared), world, auth));
    let mut killed = false;
    // Moves with the output: when it is reached, what matters is how long ago the
    // last chunk came, not when this deadline was set.
    let mut idle_deadline = idle_limit.map(|limit| tokio::time::Instant::now() + limit);
    let code = loop {
        tokio::select! {
            biased;
            Some(request) = kill_rx.recv() => {
                if !killed {
                    killed = process.signal_background(false).await;
                }
                request.complete(&job_id, killed);
            }
            _ = async { tokio::time::sleep_until(idle_deadline.expect("guarded")).await },
                if idle_deadline.is_some() && !killed =>
            {
                let limit = idle_limit.expect("a deadline has a limit");
                let quiet_until = *shared.last_output.lock().unwrap() + limit;
                if quiet_until > tokio::time::Instant::now() {
                    idle_deadline = Some(quiet_until);
                    continue;
                }
                killed = process.signal_background(false).await;
                shared.stopped_idle.store(killed, Ordering::Release);
                idle_deadline = None;
                tracing::info!(
                    pid = std::process::id(),
                    job_id = job_id.as_str(),
                    signalled = killed,
                    "background_job_stopped_idle"
                );
            }
            exit = process.wait_for_background_exit() => {
                shared.known_failed_exit.store(
                    exit.as_ref().ok().and_then(|exit| exit.code).is_some_and(|code| code != 0),
                    Ordering::Release,
                );
                break exit_code_of(exit);
            },
        }
    };
    let exited_at = tokio::time::Instant::now();
    tracing::info!(
        pid = std::process::id(),
        job_id = job_id.as_str(),
        observed_runtime_ms = (exited_at - shared.started_at).as_millis() as u64,
        exit_code = code,
        kill_requested = killed,
        "background_job_exited"
    );
    let mut tree_signalled = killed;
    // A normal fast exit closes its pipes, so the pump completes at once and no time is
    // spent here.
    if tokio::time::timeout(POST_EXIT_DRAIN_GRACE, &mut pump)
        .await
        .is_err()
    {
        if killed {
            // A holder that escaped the tree we killed: stop reading for it.
            pump.abort();
        } else {
            // The shell exited and left something running that still writes here — a
            // server it backgrounded. Report the exit, keep collecting what the server
            // says, and keep the tree killable until its output ends. Aborting the pump
            // instead would close the pipe under the server and kill it at its next write.
            shared.left_running.store(true, Ordering::Release);
            set_status(&shared, false, code);
            loop {
                tokio::select! {
                    biased;
                    _ = &mut pump => break,
                    Some(request) = kill_rx.recv() => {
                        tree_signalled = process.signal_background(true).await;
                        request.complete(&job_id, tree_signalled);
                    }
                    // As silent as a command that never exited, and as little missed.
                    _ = async { tokio::time::sleep_until(idle_deadline.expect("guarded")).await },
                        if idle_deadline.is_some() =>
                    {
                        let limit = idle_limit.expect("a deadline has a limit");
                        let quiet_until = *shared.last_output.lock().unwrap() + limit;
                        if quiet_until > tokio::time::Instant::now() {
                            idle_deadline = Some(quiet_until);
                            continue;
                        }
                        idle_deadline = None;
                        tree_signalled = process.signal_background(true).await;
                        shared.stopped_idle.store(tree_signalled, Ordering::Release);
                    }
                }
                if tree_signalled {
                    if tokio::time::timeout(POST_EXIT_DRAIN_GRACE, &mut pump)
                        .await
                        .is_err()
                    {
                        pump.abort();
                    }
                    break;
                }
            }
        }
    }
    // Close admission under the same lock used by senders. Once output has
    // ended, a queued request may acknowledge an earlier successful signal,
    // but must never attempt a new signal during finalization.
    {
        let _guard = store().lock().unwrap();
        shared.closing.store(true, Ordering::Release);
    }
    while let Ok(request) = kill_rx.try_recv() {
        request.complete(&job_id, tree_signalled);
    }
    // Local Unix waits without reaping while it might still signal the group.
    // Reap the leader now that no more requests can reach it.
    let _ = process.wait().await;
    set_status(&shared, killed, code);
    shared.left_running.store(false, Ordering::Release);
    let _ = shared.finished_at.set(tokio::time::Instant::now());
    shared.finished.store(true, Ordering::Release);
    shared.changed.notify_waiters();
    let finished_at = tokio::time::Instant::now();
    tracing::info!(
        pid = std::process::id(),
        job_id = job_id.as_str(),
        job_elapsed_ms = (finished_at - shared.started_at).as_millis() as u64,
        post_exit_ms = (finished_at - exited_at).as_millis() as u64,
        kill_requested = tree_signalled,
        "background_job_finished"
    );
    // `process` drops here. A shell that was killed takes its tree with it through the
    // local world's reaper (pgroup / job object); one that exited by itself had nothing
    // left holding its output by now.
}

fn status_line(status: &Status) -> String {
    match status {
        Status::Running => "status: running".to_string(),
        Status::Exited(code) => format!("status: exited (code {code})"),
        Status::Killed => "status: killed".to_string(),
    }
}

fn poll_status_line(r: &PollResult) -> String {
    if r.left_running {
        format!(
            "{}; what it started is still running and writing here — keep polling, or stop it \
             with bash_kill",
            status_line(&r.status)
        )
    } else {
        status_line(&r.status)
    }
}

fn default_notify_on_exit() -> bool {
    true
}

#[derive(Deserialize)]
struct StartArgs {
    command: String,
    #[serde(default = "default_notify_on_exit")]
    notify_on_exit: bool,
    /// Not a parameter of this tool, see [`super::refuse_other_directory`].
    #[serde(
        default,
        alias = "workdir",
        alias = "working_dir",
        alias = "working_directory"
    )]
    cwd: Option<String>,
}

#[derive(Deserialize)]
struct JobArgs {
    job_id: String,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PollWaitUntil {
    #[default]
    Exit,
    Output,
}

#[derive(Deserialize)]
struct PollArgs {
    job_id: String,
    #[serde(default)]
    wait_until: PollWaitUntil,
    #[serde(default)]
    wait_ms: Option<u64>,
    #[serde(default)]
    output_tail_lines: Option<u64>,
}

/// `bash_start` — spawn a command in the background and return its job id.
pub struct BashStartTool {
    label: &'static str,
    world: Arc<dyn Shell>,
    output_preview: Option<crate::tools::output_artifact::ArtifactStoreProvider>,
    /// What counts as a sensitive target — the same grant floor `bash` uses.
    sensitive: crate::tools::sensitive_path::SensitivePaths,
}

#[cfg(test)]
impl Default for BashStartTool {
    fn default() -> Self {
        Self::new(crate::tools::sensitive_path::test_guard())
    }
}

impl BashStartTool {
    /// Start jobs on this machine.
    pub fn new(sensitive: crate::tools::sensitive_path::SensitivePaths) -> Self {
        Self::with_world(Arc::new(LocalShell), sensitive)
    }

    /// Start jobs in `world` instead of on this machine.
    pub fn with_world(
        world: Arc<dyn Shell>,
        sensitive: crate::tools::sensitive_path::SensitivePaths,
    ) -> Self {
        Self {
            world,
            label: "bash_start",
            sensitive,
            output_preview: None,
        }
    }

    pub(crate) fn with_label(mut self, label: &'static str) -> Self {
        self.label = label;
        self
    }

    pub fn with_output_preview_provider(
        mut self,
        provider: crate::tools::output_artifact::ArtifactStoreProvider,
    ) -> Self {
        self.output_preview = Some(provider);
        self
    }
}

#[async_trait]
impl Tool for BashStartTool {
    fn name(&self) -> &str {
        self.label
    }
    fn description(&self) -> &str {
        macro_rules! base { () => {
        "Start a shell command in the BACKGROUND and return a job id immediately (does not \
         wait for it to finish). Use this instead of a large `timeout` for work that legitimately \
         runs longer than the foreground `bash` limit (builds, servers, long test suites). \
         Completion notifications default on in supporting hosts; do independent work or end \
         your response to await completion, then collect output with `bash_poll`. Set \
         notify_on_exit=false for servers/watchers or manual polling. Stop \
         it early with `bash_kill`. Same shell, working directory, and environment as `bash`."
        }; }
        if self
            .output_preview
            .as_ref()
            .and_then(|provider| provider())
            .is_some()
        {
            concat!(
                base!(),
                " Start the original command unchanged, without output filters or a \
                 status-printing echo: for short output set `output_tail_lines` on \
                 `bash_poll`, not here."
            )
        } else {
            base!()
        }
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "The shell command to run in the background" },
                "notify_on_exit": { "type": "boolean", "default": true,
                    "description": "Set false for servers/watchers or manual polling." }
            },
            "required": ["command"]
        })
    }
    fn risk(&self, args: &str) -> RiskLevel {
        // A backgrounded command is exactly as dangerous as a foreground one — gate the same.
        match serde_json::from_str::<StartArgs>(args) {
            Ok(a) if check_destructive_command(&a.command).is_some() => RiskLevel::Risky,
            Ok(_) => RiskLevel::Safe,
            Err(_) => RiskLevel::Risky,
        }
    }
    /// Same verdict as the foreground `bash` tool, via the SAME function — a backgrounded
    /// command is exactly as dangerous as a foreground one (see `risk` above), so its
    /// "Always" must cover the same ground: session-wide for an ordinary command, pinned to
    /// this command when the arguments name a sensitive path. Keeping a private copy here is
    /// what let the two drift apart in the first place.
    fn always_grant_scope(&self, args: &str) -> String {
        match serde_json::from_str::<StartArgs>(args) {
            Ok(a) => shell_always_grant_scope(&self.sensitive, args, &a.command),
            Err(_) => args.to_string(),
        }
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let a: StartArgs = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => {
                return err(format!(
                    "{}: invalid arguments: {e}. \
                     Expected {{\"command\":\"<shell command>\"}}.",
                    self.label
                ))
            }
        };
        if let Some(refusal) =
            super::refuse_other_directory(self.label, a.cwd.as_deref(), &ctx.working_dir)
        {
            return err(refusal);
        }
        let artifacts = self.output_preview.as_ref().and_then(|provider| provider());
        match start_with_store(&self.world, &a.command, ctx, artifacts).await {
            // The prefix up to "Collect output with bash_poll " is parsed back by
            // `started_job`. How to wait is the
            // host's call (its background completion policy): a concrete wait
            // command here is what a model copies, whatever the policy says.
            Ok(id) if a.notify_on_exit => ok(format!(
                "{}{{\"job_id\":\"{id}\"}} \
                 once it has finished; wait for it the way this host's background completion policy \
                 says. Where the host resumes you, ending your response does not end the task: the \
                 completion notice starts your next turn and you continue the remaining steps from \
                 there. Unless the host says it resumes you, use bash_poll to wait for required results \
                 before answering. Stop it with bash_kill {{\"job_id\":\"{id}\"}}.",
                receipt_head(&id)
            )),
            Ok(id) => ok(format!(
                "{}for the same job. \
                 For current progress, use {{\"job_id\":\"{id}\",\"wait_ms\":0}} once. \
                 To wait for completion, use {{\"job_id\":\"{id}\",\"wait_ms\":{MAX_POLL_WAIT_MS}}}. \
                 To return early on new output, add wait_until=\"output\" to a positive wait. \
                 If the job is expected to run longer than that, wait the FULL cap in one call \
                 instead of polling with a short wait_ms repeatedly — a short wait that finds no \
                 new output just burns a round. \
                 Repeat a wait only while running. Do not sleep or restart the command. \
                 Stop it with bash_kill {{\"job_id\":\"{id}\"}}.",
                receipt_head(&id)
            )),
            Err(e) => err(e),
        }
    }
}

/// `bash_poll` — read new output from a background job and its status.
#[derive(Default)]
pub struct BashPollTool;

// Observation follows the execution future, never a process-wide job lookup.
// Concurrent calls are correlated by the source id installed by the dispatcher.
tokio::task_local! {
    static LIVE_POLLS: std::cell::RefCell<std::collections::HashSet<String>>;
}

impl BashPollTool {
    /// Observe live polls for one call or batch. Dropping the future also
    /// drops its observations. Nested observers are independent.
    pub async fn observe_pending<T>(
        work: impl std::future::Future<Output = T>,
    ) -> (T, std::collections::HashSet<String>) {
        LIVE_POLLS
            .scope(Default::default(), async {
                let result = work.await;
                (result, LIVE_POLLS.with(|ids| ids.take()))
            })
            .await
    }

    /// Report that a poll still had an active writer at the time of the read.
    /// A single-call observer forwards this to its enclosing batch on success.
    pub fn report_pending(call_id: &str) {
        let _ = LIVE_POLLS.try_with(|ids| ids.borrow_mut().insert(call_id.to_owned()));
    }

    /// Exact prefix for an over-limit wait, including its trailing newline.
    /// The TUI uses the same text to distinguish an idle poll from job output.
    pub fn wait_clamp_notice(requested_wait: u64) -> Option<String> {
        (requested_wait > MAX_POLL_WAIT_MS).then(|| {
            format!(
                "[note: `wait_ms` clamped to {MAX_POLL_WAIT_MS}ms — this tool allows at most \
             that; you requested {requested_wait}ms. A wait still returns early the moment \
             the job exits, changes status or produces output (the latter only with \
             wait_until=output).]\n"
            )
        })
    }

    /// Exact prefix for a short wait that ended with the job still running and
    /// nothing new from it, trailing newline included: the shape of a model that
    /// polls every minute for a build of many. Only for a wait that was asked for
    /// and is no more than half of the longest; `None` for the default wait and
    /// for `wait_ms` 0, which ask how the job is and wait for nothing.
    ///
    /// Whether to wait again is the reader's: the host may resume it instead.
    pub fn short_wait_notice(requested_wait: Option<u64>) -> Option<String> {
        let wait = requested_wait.filter(|wait| (1..=MAX_POLL_WAIT_MS / 2).contains(wait))?;
        Some(format!(
            "[note: the job is still running, with no new output in {wait}ms. If you wait for it \
             again, wait once with {{\"wait_ms\":{MAX_POLL_WAIT_MS}}} (it returns early when the \
             job ends), or with wait_until=\"output\" for its next output, instead of repeating \
             a short wait. Do not restart the job.]\n"
        ))
    }

    /// The prefix this tool puts on the result of a poll that asked for
    /// `requested_wait` and found the job running and quiet. A front end that
    /// groups quiet polls takes it off before asking whether there is output.
    pub fn idle_notice(requested_wait: Option<u64>) -> Option<String> {
        requested_wait
            .and_then(Self::wait_clamp_notice)
            .or_else(|| Self::short_wait_notice(requested_wait))
    }

    pub fn with_output_preview(store: Arc<crate::tools::ArtifactStore>) -> impl Tool {
        Self::with_output_preview_provider(Arc::new(move || Some(store.clone())))
    }

    pub fn with_output_preview_provider(
        provider: crate::tools::output_artifact::ArtifactStoreProvider,
    ) -> impl Tool {
        PreviewedPoll(provider)
    }
}

struct PreviewedPoll(crate::tools::output_artifact::ArtifactStoreProvider);

#[async_trait]
impl Tool for PreviewedPoll {
    fn name(&self) -> &str {
        BashPollTool.name()
    }
    fn description(&self) -> &str {
        if (self.0)().is_some() {
            poll_description(true)
        } else {
            BashPollTool.description()
        }
    }
    fn parameters_schema(&self) -> Value {
        let mut schema = BashPollTool.parameters_schema();
        if (self.0)().is_some() {
            crate::tools::output_artifact::add_shell_preview_schema(&mut schema);
        }
        schema
    }
    fn read_only_hint(&self) -> bool {
        BashPollTool.read_only_hint()
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        let preview = (self.0)().map(crate::tools::ArtifactMiddleware::new);
        execute_poll(args, ctx, preview.as_ref()).await
    }
}

fn poll_description(preview: bool) -> &'static str {
    macro_rules! base { () => {
        "Read a background job's status and output since the last poll. Read-only. \
         For current progress, call once with wait_ms=0 to return immediately. \
         Omitting wait_ms can block. To wait for new output, use wait_until=output \
         with a positive wait_ms. For completion, if notifications are enabled and the host \
         resumes you, end your response and collect once with wait_ms=0 after notification. \
         Otherwise use a long wait_ms and repeat only while running. A timeout leaves the \
         job running. Do not restart it, use shell sleep, or narrate empty checks."
    }; }
    if preview {
        concat!(
            base!(),
            " Pass `output_tail_lines: 12` for a short tail with the job's real status, \
             not a filter or a closing echo in the command. For a truncated report, follow `fetch_output` \
             pages for the omitted evidence before summarizing. Do not restart the job to recover output."
        )
    } else {
        base!()
    }
}

#[async_trait]
impl Tool for BashPollTool {
    fn name(&self) -> &str {
        "bash_poll"
    }
    fn description(&self) -> &str {
        poll_description(false)
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "job_id": { "type": "string", "description": "The job id returned by bash_start" },
                "wait_until": { "type": "string", "enum": ["exit", "output"], "default": "exit", "description": "exit (default) accumulates output during the wait; output returns early on new output. Both return on status changes." },
                "wait_ms": { "type": "integer", "minimum": 0, "default": DEFAULT_POLL_WAIT_MS, "description": "Maximum wait in milliseconds, clamped to this tool's maximum; 0 checks immediately." }
            },
            "required": ["job_id"]
        })
    }
    fn read_only_hint(&self) -> bool {
        true
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        execute_poll(args, ctx, None).await
    }
}

async fn execute_poll(
    args: &str,
    ctx: &ToolContext,
    preview: Option<&crate::tools::ArtifactMiddleware>,
) -> ToolResult {
    let a: PollArgs = match serde_json::from_str(args) {
        Ok(a) => a,
        Err(e) => {
            return err(format!(
                "bash_poll: invalid arguments: {e}. Expected {{\"job_id\":\"<id>\"}}."
            ))
        }
    };
    let preview_lines = match crate::tools::output_artifact::shell_preview_lines(
        a.output_tail_lines,
        preview.is_some(),
    ) {
        Ok(lines) => lines,
        Err(error) => return err(format!("bash_poll: {error}")),
    };
    let requested_wait = a.wait_ms.unwrap_or(DEFAULT_POLL_WAIT_MS);
    if let Err(e) = wait_for_poll(&a.job_id, requested_wait, a.wait_until, ctx).await {
        return err(e);
    }
    loop {
        let mut r = match snapshot_poll(&a.job_id, preview) {
            Ok(r) => r,
            Err(e) => return err(e),
        };
        let status = poll_status_line(&r);
        let archive = r.publish(preview, preview_lines, &status).await;
        if ctx.cancel.is_cancelled() {
            return err("bash_poll: cancelled. The job's output remains available.");
        }
        if !r.commit(&a.job_id) {
            continue;
        }
        if r.left_running || matches!(r.status, Status::Running) {
            if let Some(id) = ctx.progress.source_id() {
                BashPollTool::report_pending(id);
            }
        }
        let mut result = match archive {
            Some(Ok(body)) => ok(body),
            other => {
                let notice = match other {
                    Some(Err(reason)) => format!(
                        "[Full job output unavailable: {reason}. Only retained output follows.]\n"
                    ),
                    _ if r.truncated => "[earlier output dropped — buffer is capped]\n".into(),
                    _ => String::new(),
                };
                let mut body = notice.clone();
                body.push_str(&r.text);
                if !body.is_empty() && !body.ends_with('\n') {
                    body.push('\n');
                }
                body.push_str(&status);
                let mut result = ok(body);
                if let (Some(lines), Some(preview)) = (preview_lines, preview) {
                    preview.shell_tail(&mut result, lines, &status, true, &notice);
                }
                result
            }
        };
        // shell_tail only emits its notice when it truncates. Prefix the
        // final preview instead, leaving the terminal status line intact.
        if let Some(note) = BashPollTool::wait_clamp_notice(requested_wait) {
            result.content.insert_str(0, &note);
        }
        if r.range.is_empty() && matches!(r.status, Status::Running) && !r.left_running {
            if let Some(note) = BashPollTool::short_wait_notice(a.wait_ms) {
                result.content.insert_str(0, &note);
            }
        }
        if r.stopped_idle {
            result
                .content
                .insert_str(0, &format!("[{}]\n", idle_stop_note()));
        }
        if r.exit_status_note && matches!(r.status, Status::Running | Status::Exited(0)) {
            super::exit_diagnostic::append_note(&mut result, preview.is_some());
        }
        return result;
    }
}

/// `bash_kill` — stop a background job and reap its whole process tree.
#[derive(Default)]
pub struct BashKillTool;

#[async_trait]
impl Tool for BashKillTool {
    fn name(&self) -> &str {
        "bash_kill"
    }
    fn description(&self) -> &str {
        "Stop a background `bash_start` job and kill its whole process tree. Poll once more \
         afterwards to collect any final output."
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "job_id": { "type": "string", "description": "The job id returned by bash_start" }
            },
            "required": ["job_id"]
        })
    }
    async fn execute(&self, args: &str, _ctx: &ToolContext) -> ToolResult {
        let a: JobArgs = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => {
                return err(format!(
                    "bash_kill: invalid arguments: {e}. Expected {{\"job_id\":\"<id>\"}}."
                ))
            }
        };
        match kill(&a.job_id) {
            Ok(message) => ok(message),
            Err(e) => err(e),
        }
    }
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;
    use std::path::Path;

    /// The schema's `wait_ms.default` is what the model reads. It now interpolates
    /// `DEFAULT_POLL_WAIT_MS`, so a constant change flows through automatically — what this
    /// test guards is the CONSTANT's value itself: if someone edits `DEFAULT_POLL_WAIT_MS`
    /// without intent, the advertised default moves with it and this assertion catches the
    /// unintended change. (Asserting `== DEFAULT_POLL_WAIT_MS` would be a tautology now.)
    #[test]
    fn poll_schema_default_wait_is_the_intended_ten_seconds() {
        let schema = BashPollTool.parameters_schema();
        assert_eq!(
            schema["properties"]["wait_ms"]["default"].as_u64(),
            Some(10_000),
            "schema default must stay the intended 10s: {}",
            schema["properties"]["wait_ms"]
        );
    }

    /// `bash_start` must reach the SAME "Always allow" verdict as foreground `bash` — its
    /// own `risk` says a backgrounded command is exactly as dangerous. This asserts the two
    /// agree rather than each keeping a private copy of the scope rule, which is exactly how
    /// the foreground bug ("点了总是允许，bash 还是每次都问") survived as long as it did.
    #[test]
    fn always_grant_scope_matches_the_foreground_bash_tool() {
        use crate::tools::bash::BashTool;
        let scope = |cmd: &str| {
            let args = serde_json::json!({ "command": cmd }).to_string();
            (
                BashTool::default().always_grant_scope(&args),
                BashStartTool::default().always_grant_scope(&args),
            )
        };
        // Ordinary command: session-wide on BOTH, so one "Always" stops the next re-prompt.
        let (fg, bg) = scope("rm -rf victim");
        assert_eq!(fg, bg);
        assert_eq!(
            bg, "",
            "a backgrounded ordinary command grants session-wide"
        );
        // Two different ordinary commands share the key.
        assert_eq!(scope("rm -rf a").1, scope("python3 x.py > out.json").1);
        // Sensitive target: command-scoped on BOTH (the hard floor holds in the background too).
        let (fg, bg) = scope("cat ~/.ssh/id_rsa");
        assert_eq!(fg, bg);
        assert_ne!(bg, "", "a sensitive target must not take the tool-wide key");
    }

    fn local() -> Arc<dyn Shell> {
        Arc::new(LocalShell)
    }

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            working_dir: dir.to_path_buf(),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn over_ceiling_short_preview_keeps_notice_output_and_status() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::tools::ArtifactStore::new(dir.path()));
        let tool = BashPollTool::with_output_preview(store);
        let (id, tx, _process) = poll_job().await;
        tx.send(Chunk::Stdout(b"short output\n".to_vec())).unwrap();
        let wait = MAX_POLL_WAIT_MS + 1;
        let args = json!({"job_id": id, "wait_ms": wait, "output_tail_lines": 2});
        let result = tool.execute(&args.to_string(), &ctx(Path::new("."))).await;
        let note = BashPollTool::wait_clamp_notice(wait).unwrap();
        assert_eq!(
            result.content,
            format!("{note}short output\nstatus: running")
        );
        kill(&id).unwrap();
        drain(&id).await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn over_ceiling_clamp_note_survives_the_preview_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::tools::ArtifactStore::new(dir.path()));
        let tool = BashPollTool::with_output_preview(store.clone());
        let (id, tx, _process) = poll_job().await;
        // Big output so the tail rewrite actually truncates.
        let mut bytes = vec![b'x'; MAX_OUTPUT_BYTES + 100];
        bytes.extend_from_slice(b"\nlast output\n");
        tx.send(Chunk::Stdout(bytes)).unwrap();
        tokio::task::yield_now().await;
        let args = json!({"job_id": id, "wait_ms": u64::MAX, "output_tail_lines": 2}).to_string();
        let result = tool.execute(&args, &ctx(Path::new("."))).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(
            result
                .content
                .contains(&format!("clamped to {MAX_POLL_WAIT_MS}ms")),
            "clamp note must survive preview truncation: {}",
            result.content
        );
        assert_eq!(
            result.content.lines().rev().find(|l| !l.trim().is_empty()),
            Some("status: running"),
            "status must remain the last non-empty line: {}",
            result.content
        );
        kill(&id).unwrap();
        drain(&id).await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn large_job_recovers_unread_bytes_then_publishes_the_whole_job() {
        use crate::tools::{ArtifactStore, FetchOutputTool};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::new(dir.path()));
        let (id, tx, process) = poll_job_with_store("build", Some(store.clone())).await;
        let tool = BashPollTool::with_output_preview(store.clone());
        let ctx = ctx(dir.path());
        let args = json!({"job_id":id,"wait_ms":0,"output_tail_lines":1}).to_string();
        tx.send(out("first poll\n")).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        let first = tool.execute(&args, &ctx).await;
        assert_eq!(first.content, "first poll\nstatus: running");
        let output = format!(
            "start\n{}中间证据{}\nend\n",
            "x".repeat(140_000),
            "y".repeat(140_000)
        );
        tx.send(out(&format!("\x1b[31m{output}\x1b[0m"))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        let running = tool.execute(&args, &ctx).await;
        assert!(
            running.content.contains("this poll only"),
            "{}",
            running.content
        );
        assert!(!running.content.contains("dropped"));
        assert!(running.content.ends_with("end\nstatus: running"));
        let key = crate::tools::output_artifact::artifact_id(output.as_bytes());
        assert!(running.content.contains(&key));
        assert_eq!(
            store.get(&key, 0, usize::MAX).unwrap().unwrap(),
            output.as_bytes()
        );
        assert_eq!(tool.execute(&args, &ctx).await.content, "status: running");
        tx.send(Chunk::Stderr(b"final stderr\n".to_vec())).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        process.finish.cancel();
        let done = tool.execute(&json!({"job_id":id}).to_string(), &ctx).await;
        assert!(done.content.contains("whole job") && done.content.contains("fetch_output"));
        assert!(done
            .content
            .ends_with("final stderr\nstatus: exited (code 0)"));
        assert!(!done.content.contains("first poll"));
        assert_eq!(job_finished(&id), None);
        let full = format!("first poll\n{output}final stderr\n");
        let key = crate::tools::output_artifact::artifact_id(full.as_bytes());
        assert!(done.content.contains(&key));
        let fetch = FetchOutputTool::new(store);
        let mut recovered = String::new();
        while recovered.len() < full.len() {
            let args = json!({"artifact_id":key,"offset": recovered.len()});
            let result = fetch.execute(&args.to_string(), &ctx).await;
            assert!(!result.is_error, "{}", result.content);
            let (body, hint) = result.content.rsplit_once("\n\n[showing bytes ").unwrap();
            assert!(!body.is_empty());
            recovered.push_str(body);
            if recovered.len() < full.len() {
                assert!(hint.contains(&format!("offset={}", recovered.len())));
            }
        }
        assert_eq!(recovered, full);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn abandoned_and_racing_polls_do_not_consume_or_replay_the_same_capture() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::tools::ArtifactStore::new(dir.path()));
        let (id, tx, process) = poll_job_with_store("build", Some(store.clone())).await;
        let preview = crate::tools::ArtifactMiddleware::new(store.clone());
        let tool = BashPollTool::with_output_preview(store);
        let ctx = ctx(dir.path());
        let args = json!({"job_id":id,"wait_ms":0}).to_string();
        tx.send(out(&"a".repeat(MAX_OUTPUT_BYTES + 1))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        // A dropped future after taking the snapshot leaves all bytes unread.
        let abandoned = snapshot_poll(&id, Some(&preview)).unwrap();
        assert!(abandoned.archive.is_some());
        drop(abandoned);
        let (first, second) = tokio::join!(tool.execute(&args, &ctx), tool.execute(&args, &ctx));
        let replies = [first.content, second.content];
        assert_eq!(
            replies
                .iter()
                .filter(|s| s.contains("this poll only"))
                .count(),
            1
        );
        assert!(replies.iter().any(|s| s == "status: running"));
        process.finish.cancel();
        let done = tool.execute(&json!({"job_id":id}).to_string(), &ctx).await;
        assert!(done.content.contains("whole job"));
        assert_eq!(job_finished(&id), None);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn small_polls_can_be_recovered_as_one_report_when_the_job_exits() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::tools::ArtifactStore::new(dir.path()));
        let (id, tx, process) = poll_job_with_store("build", Some(store.clone())).await;
        let poll = BashPollTool::with_output_preview(store.clone());
        let ctx = ctx(dir.path());
        let args = json!({"job_id": id, "wait_ms": 0}).to_string();
        let full = ["a".repeat(35_000), "b".repeat(25_000)];
        for part in &full {
            tx.send(out(part)).unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert_eq!(
                poll.execute(&args, &ctx).await.content,
                format!("{part}\nstatus: running")
            );
        }
        process.finish.cancel();
        let done = poll.execute(&json!({"job_id":id}).to_string(), &ctx).await;
        let full = full.concat();
        let key = crate::tools::output_artifact::artifact_id(full.as_bytes());
        assert!(done.content.contains(&key) && done.content.contains("whole job"));
        assert!(done.content.ends_with("status: exited (code 0)"));
        assert_eq!(
            store.get(&key, 0, usize::MAX).unwrap().unwrap(),
            full.as_bytes()
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn timed_out_foreground_job_preserves_its_early_output_and_splits_at_utf8_boundaries() {
        use crate::tools::output_artifact::{ArtifactStore, MAX_ARTIFACT_BYTES};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::new(dir.path()));
        let (tool, tx, process) = foreground(Some(true));
        let tool = tool.with_output_preview(store.clone());
        let ctx = ctx(dir.path());
        let prefix = "p".repeat(MAX_OUTPUT_BYTES + 5);
        tx.send(out(&prefix)).unwrap();
        let receipt = tool
            .execute(r#"{"command":"build","timeout":5}"#, &ctx)
            .await;
        let id = started_job(&receipt.content).unwrap();
        let padding = "q".repeat(MAX_ARTIFACT_BYTES - prefix.len() - 1);
        tx.send(out(&padding)).unwrap();
        tx.send(out("界\nfinal\n")).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        process.finish.cancel();
        let result = BashPollTool::with_output_preview(store.clone())
            .execute(&json!({"job_id":id}).to_string(), &ctx)
            .await;
        assert!(result.content.contains("Part 2"), "{}", result.content);
        assert!(result.content.ends_with("final\nstatus: exited (code 0)"));
        for part in [format!("{prefix}{padding}"), "界\nfinal\n".to_owned()] {
            let key = crate::tools::output_artifact::artifact_id(part.as_bytes());
            assert!(result.content.contains(&key));
            assert_eq!(
                store.get(&key, 0, usize::MAX).unwrap().unwrap(),
                part.as_bytes()
            );
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_different_artifact_store_cannot_publish_a_jobs_archived_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let source = Arc::new(crate::tools::ArtifactStore::new(dir.path().join("owner")));
        let sink = Arc::new(crate::tools::ArtifactStore::new(dir.path().join("other")));
        let (id, tx, process) = poll_job_with_store("build", Some(source)).await;
        tx.send(out(&format!(
            "private prefix{}",
            "z".repeat(MAX_OUTPUT_BYTES)
        )))
        .unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        process.finish.cancel();
        let result = BashPollTool::with_output_preview(sink)
            .execute(&json!({"job_id":id}).to_string(), &ctx(dir.path()))
            .await;
        assert!(result.content.contains("earlier output dropped"));
        assert!(!result.content.contains("private prefix"));
        assert!(!result.content.contains("whole job"));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn poll_tail_keeps_drop_notice_status_and_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(crate::tools::ArtifactStore::new(dir.path()));
        let tool = BashPollTool::with_output_preview(store.clone());
        let (id, tx, _process) = poll_job().await;
        let mut bytes = vec![b'x'; MAX_OUTPUT_BYTES + 100];
        bytes.extend_from_slice(b"\nlast output\n");
        tx.send(Chunk::Stdout(bytes)).unwrap();
        tokio::task::yield_now().await;
        let args = json!({"job_id":id,"wait_ms":0,"output_tail_lines":2}).to_string();
        let mut context = ctx(Path::new("."));
        context.progress = context.progress.for_call("poll-1");
        let (result, pending) = BashPollTool::observe_pending(tool.execute(&args, &context)).await;
        assert!(pending.contains("poll-1"));
        assert!(
            result.content.starts_with("[earlier output dropped"),
            "{}",
            result.content
        );
        assert!(result.content.ends_with("last output\nstatus: running"));
        let files: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|f| f.unwrap())
            .filter(|e| e.file_name() != ".gitignore")
            .collect();
        assert_eq!(files.len(), 1);
        let captured = std::fs::read_to_string(files[0].path()).unwrap();
        assert!(captured.starts_with("[earlier output dropped"));
        assert!(captured.len() > result.content.len());
        let immediate = json!({"job_id":id,"wait_ms":0}).to_string();
        assert_eq!(
            BashPollTool
                .execute(&immediate, &ctx(Path::new(".")))
                .await
                .content,
            "status: running"
        );

        tx.send(Chunk::Stdout(b"unread\n".to_vec())).unwrap();
        tokio::task::yield_now().await;
        let invalid = json!({"job_id":id,"wait_ms":0,"output_tail_lines":0}).to_string();
        assert!(tool.execute(&invalid, &ctx(Path::new("."))).await.is_error);
        assert!(
            BashPollTool
                .execute(&args, &ctx(Path::new(".")))
                .await
                .is_error
        );
        assert!(BashPollTool
            .execute(&immediate, &ctx(Path::new(".")))
            .await
            .content
            .starts_with("unread\n"));
        kill(&id).unwrap();
        drain(&id).await;
    }

    /// Poll at 20ms until finished (nothing left running) or a ~2s budget, accumulating
    /// every chunk.
    async fn drain(id: &str) -> (String, Status) {
        let mut collected = String::new();
        let mut status = Status::Running;
        for _ in 0..100 {
            match poll(id) {
                Ok(r) => {
                    collected.push_str(&r.text);
                    status = r.status.clone();
                    if !matches!(status, Status::Running) && !r.left_running {
                        break;
                    }
                }
                Err(_) => break, // reaped after a prior terminal poll
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (collected, status)
    }

    /// A world that never spawns anything and says so.
    struct Elsewhere(Mutex<Vec<String>>);

    struct Canned(Mutex<Option<crate::world::Chunk>>);

    #[async_trait]
    impl Process for Canned {
        async fn next_chunk(&self) -> Option<crate::world::Chunk> {
            self.0.lock().unwrap().take()
        }
        async fn wait(&self) -> Result<Exit, String> {
            Ok(Exit {
                code: Some(0),
                signal: None,
            })
        }
        async fn kill(&self) {}
    }

    #[async_trait]
    impl Shell for Elsewhere {
        fn describe(&self) -> String {
            "elsewhere".into()
        }
        async fn spawn(
            &self,
            command: &str,
            _options: &SpawnOptions,
        ) -> Result<Arc<dyn Process>, crate::world::SpawnError> {
            self.0.lock().unwrap().push(command.to_string());
            Ok(Arc::new(Canned(Mutex::new(Some(
                crate::world::Chunk::Stdout(b"ran elsewhere".to_vec()),
            )))))
        }
    }

    #[tokio::test]
    async fn a_job_runs_in_the_world_it_was_started_in() {
        // The claim this file makes since it stopped spawning for itself: point
        // `shell` elsewhere and a background job goes there, and its output comes
        // back from there. `echo` never runs on this machine.
        let d = tempfile::tempdir().unwrap();
        let world = Arc::new(Elsewhere(Mutex::new(Vec::new())));
        let as_shell: Arc<dyn Shell> = world.clone();
        let id = start(&as_shell, "echo local", &ctx(d.path()))
            .await
            .unwrap();
        let (out, status) = drain(&id).await;
        assert_eq!(out, "ran elsewhere");
        assert_eq!(status, Status::Exited(0));
        assert_eq!(*world.0.lock().unwrap(), vec!["echo local".to_string()]);
    }

    struct AuthProcess {
        chunks: Mutex<std::collections::VecDeque<crate::world::Chunk>>,
        drained: tokio::sync::Notify,
        finish: tokio_util::sync::CancellationToken,
        exit: Exit,
    }

    #[async_trait]
    impl Process for AuthProcess {
        async fn next_chunk(&self) -> Option<crate::world::Chunk> {
            let chunk = self.chunks.lock().unwrap().pop_front();
            if chunk.is_some() {
                return chunk;
            }
            self.drained.notify_one();
            self.finish.cancelled().await;
            None
        }
        async fn wait(&self) -> Result<Exit, String> {
            self.finish.cancelled().await;
            Ok(self.exit)
        }
        async fn kill(&self) {
            self.finish.cancel();
        }
    }

    struct AuthWorld(Arc<AuthProcess>);
    #[async_trait]
    impl Shell for AuthWorld {
        fn describe(&self) -> String {
            "scripted Git output".into()
        }
        async fn spawn(
            &self,
            _: &str,
            _: &SpawnOptions,
        ) -> Result<Arc<dyn Process>, crate::world::SpawnError> {
            Ok(self.0.clone())
        }
    }

    async fn auth_job(chunks: Vec<crate::world::Chunk>, exit: Exit) -> (String, Arc<AuthProcess>) {
        let process = Arc::new(AuthProcess {
            chunks: Mutex::new(chunks.into()),
            drained: tokio::sync::Notify::new(),
            finish: tokio_util::sync::CancellationToken::new(),
            exit,
        });
        let world: Arc<dyn Shell> = Arc::new(AuthWorld(process.clone()));
        let id = start(&world, "git push", &ctx(Path::new(".")))
            .await
            .unwrap();
        process.drained.notified().await;
        (id, process)
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_full_store_makes_room_only_from_ended_killed_jobs() {
        let exit = Exit {
            code: Some(0),
            signal: None,
        };
        let mut ids = Vec::new();
        for _ in 0..MAX_BACKGROUND_JOBS {
            ids.push(auth_job(Vec::new(), exit).await.0);
        }
        let extra = || -> Arc<dyn Shell> {
            Arc::new(AuthWorld(Arc::new(AuthProcess {
                chunks: Mutex::new(Default::default()),
                drained: tokio::sync::Notify::new(),
                finish: tokio_util::sync::CancellationToken::new(),
                exit,
            })))
        };
        assert!(
            start(&extra(), "more", &ctx(Path::new("."))).await.is_err(),
            "running jobs keep their slots"
        );
        kill(&ids[0]).unwrap();
        while !store().lock().unwrap()[&ids[0]]
            .shared
            .finished
            .load(Ordering::Acquire)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let id = start(&extra(), "more", &ctx(Path::new(".")))
            .await
            .expect("an ended killed job gives up its slot");
        {
            let jobs = store().lock().unwrap();
            assert!(!jobs.contains_key(&ids[0]));
            assert!(ids[1..].iter().all(|id| jobs.contains_key(id)));
            assert!(jobs.contains_key(&id));
        }
        // Cleanup — STORE is process-global and shared by every test in this
        // binary. The slots this test occupies must be given back, or every
        // later `start()` in another test fails with "too many background
        // jobs". kill flips each to Killed; drain's terminal poll reaps it.
        for leftover in ids[1..].iter().chain(std::iter::once(&id)) {
            kill(leftover).unwrap();
            drain(leftover).await;
        }
        let store = store().lock().unwrap();
        for gone in ids.iter().chain(std::iter::once(&id)) {
            assert!(
                !store.contains_key(gone),
                "this test leaked job {gone} into the process-global store"
            );
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_full_store_gives_up_the_job_nobody_collected_the_longest() {
        let exit = Exit {
            code: Some(0),
            signal: None,
        };
        let mut ids = Vec::new();
        for i in 0..MAX_BACKGROUND_JOBS {
            let (id, process) = auth_job(Vec::new(), exit).await;
            // Two end by themselves, one after the other; the rest keep running.
            if i < 2 {
                process.finish.cancel();
                while job_finished(&id) != Some(true) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            ids.push(id);
        }
        assert!(
            check_capacity().is_err(),
            "a result that has only just arrived is not thrown away"
        );
        tokio::time::sleep(UNCOLLECTED_KEEP).await;
        check_capacity().expect("the one that waited longest gives up its slot");
        assert_eq!(job_finished(&ids[0]), None);
        assert_eq!(job_finished(&ids[1]), Some(true), "one slot was enough");
        poll(&ids[1]).unwrap();
        for id in &ids[2..] {
            kill(id).unwrap();
            drain(id).await;
        }
    }

    struct PollProcess {
        chunks: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Chunk>>,
        finish: tokio_util::sync::CancellationToken,
    }

    #[async_trait]
    impl Process for PollProcess {
        async fn next_chunk(&self) -> Option<Chunk> {
            let mut chunks = self.chunks.lock().await;
            tokio::select! {
                _ = self.finish.cancelled() => None,
                chunk = chunks.recv() => chunk,
            }
        }
        async fn wait(&self) -> Result<Exit, String> {
            self.finish.cancelled().await;
            Ok(Exit {
                code: Some(0),
                signal: None,
            })
        }
        async fn kill(&self) {
            self.finish.cancel();
        }
    }

    struct PollWorld(Arc<PollProcess>);

    #[async_trait]
    impl Shell for PollWorld {
        fn describe(&self) -> String {
            "scripted build".into()
        }
        async fn spawn(
            &self,
            _: &str,
            _: &SpawnOptions,
        ) -> Result<Arc<dyn Process>, crate::world::SpawnError> {
            Ok(self.0.clone())
        }
    }

    async fn poll_job() -> (
        String,
        tokio::sync::mpsc::UnboundedSender<Chunk>,
        Arc<PollProcess>,
    ) {
        poll_job_for("build").await
    }

    async fn poll_job_for(
        command: &str,
    ) -> (
        String,
        tokio::sync::mpsc::UnboundedSender<Chunk>,
        Arc<PollProcess>,
    ) {
        poll_job_with_store(command, None).await
    }

    async fn poll_job_with_store(
        command: &str,
        artifacts: Option<Arc<crate::tools::ArtifactStore>>,
    ) -> (
        String,
        tokio::sync::mpsc::UnboundedSender<Chunk>,
        Arc<PollProcess>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let process = Arc::new(PollProcess {
            chunks: tokio::sync::Mutex::new(rx),
            finish: tokio_util::sync::CancellationToken::new(),
        });
        let world: Arc<dyn Shell> = Arc::new(PollWorld(process.clone()));
        let context = ctx(Path::new("."));
        let id = if let Some(store) = artifacts {
            let start =
                BashStartTool::with_world(world, crate::tools::sensitive_path::test_guard())
                    .with_output_preview_provider(Arc::new(move || Some(store.clone())));
            let receipt = start
                .execute(&json!({"command":command}).to_string(), &context)
                .await;
            assert!(!receipt.is_error, "{}", receipt.content);
            started_job(&receipt.content).unwrap().to_owned()
        } else {
            start(&world, command, &context).await.unwrap()
        };
        (id, tx, process)
    }

    struct Keep(bool);
    impl super::super::TimeoutPolicy for Keep {
        fn keeps_running(&self) -> bool {
            self.0
        }
    }

    type Feed = tokio::sync::mpsc::UnboundedSender<Chunk>;

    /// `bash` over a scripted process, whose timeout keeps the command or not.
    fn foreground(keep: Option<bool>) -> (super::super::BashTool, Feed, Arc<PollProcess>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let process = Arc::new(PollProcess {
            chunks: tokio::sync::Mutex::new(rx),
            finish: tokio_util::sync::CancellationToken::new(),
        });
        let mut tool = super::super::BashTool::with_world(
            Arc::new(PollWorld(process.clone())),
            crate::tools::sensitive_path::SensitivePaths::new("/tmp/product", ".product"),
        );
        if let Some(keep) = keep {
            tool = tool.with_timeout_policy(Arc::new(Keep(keep)));
        }
        (tool, tx, process)
    }

    fn out(text: &str) -> Chunk {
        Chunk::Stdout(text.as_bytes().to_vec())
    }

    #[test]
    fn a_polled_status_is_read_back_as_it_was_written() {
        for (status, left_running, want) in [
            (Status::Running, false, PolledStatus::Running),
            (Status::Exited(0), false, PolledStatus::Exited(0)),
            (Status::Exited(-1), false, PolledStatus::Exited(-1)),
            (Status::Exited(0), true, PolledStatus::Running),
            (Status::Killed, false, PolledStatus::Killed),
        ] {
            let line = poll_status_line(&PollResult {
                range: 0..0,
                archive: None,
                text: String::new(),
                status,
                truncated: false,
                left_running,
                stopped_idle: false,
                exit_status_note: false,
            });
            let body = "status: exited (code 9)\nlast\n";
            assert_eq!(polled_status(&line), Some((want, "")));
            assert_eq!(polled_status(&format!("{body}{line}")), Some((want, body)));
            let mut noted = crate::tools::ok(format!("{body}{line}"));
            super::super::exit_diagnostic::append_note(&mut noted, true);
            assert_eq!(polled_status(&noted.content), Some((want, body)));
        }
        assert_eq!(polled_status("no status: running here"), None);
        assert_eq!(polled_status(""), None);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_timed_out_command_is_killed_unless_the_host_keeps_it() {
        for keep in [None, Some(false), Some(true)] {
            let (tool, _tx, process) = foreground(keep);
            let result = tool
                .execute(r#"{"command":"build","timeout":5}"#, &ctx(Path::new(".")))
                .await;
            let kept = keep == Some(true);
            assert_eq!(process.finish.is_cancelled(), !kept, "{keep:?}");
            assert_eq!(result.is_error, !kept, "{}", result.content);
            assert_eq!(started_job(&result.content).is_some(), kept);
            assert_eq!(
                tool.parameters_schema()["properties"]["timeout"]["description"]
                    .as_str()
                    .unwrap()
                    .contains("background job"),
                kept,
                "the model is told only what will happen"
            );
            if let Some(id) = started_job(&result.content) {
                assert!(
                    result.content.contains("Do NOT run it again")
                        && result.content.contains("does not mean it hung")
                );
                drop_job(id).await.unwrap();
            }
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn output_on_both_sides_of_the_timeout_arrives_once() {
        for live in [false, true] {
            let (tool, tx, process) = foreground(Some(true));
            let mut ctx = ctx(Path::new("."));
            if live {
                ctx.progress = atomcode_kernel::tool::ProgressSink::new(Arc::new(|_| {}));
            }
            tx.send(out("before-1\n")).unwrap();
            tx.send(Chunk::Stderr(b"before-2\n".to_vec())).unwrap();
            let result = tool
                .execute(r#"{"command":"build","timeout":5}"#, &ctx)
                .await;
            assert!(
                result.content.ends_with("before-1\nbefore-2\n"),
                "live={live}: {}",
                result.content
            );
            let id = started_job(&result.content).unwrap().to_owned();
            tx.send(out("after\n")).unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            process.finish.cancel();
            let (rest, status) = drain(&id).await;
            assert_eq!(
                rest, "after\n",
                "live={live}: nothing lost, nothing repeated"
            );
            assert_eq!(status, Status::Exited(0));
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_receipt_that_could_not_show_everything_leaves_it_all_to_the_poll() {
        let (tool, tx, process) = foreground(Some(true));
        let long = format!("HEAD\n{}", "x".repeat(10_000));
        tx.send(out(&long)).unwrap();
        let result = tool
            .execute(r#"{"command":"build","timeout":5}"#, &ctx(Path::new(".")))
            .await;
        assert!(!result.content.contains("HEAD"));
        let id = started_job(&result.content).unwrap().to_owned();
        process.finish.cancel();
        assert_eq!(drain(&id).await.0, long);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_cancel_before_the_timeout_leaves_no_job() {
        let (tool, _tx, process) = foreground(Some(true));
        let ctx = ctx(Path::new("."));
        let cancel = ctx.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            cancel.cancel();
        });
        let result = tool
            .execute(r#"{"command":"build","timeout":5}"#, &ctx)
            .await;
        assert!(process.finish.is_cancelled());
        assert_eq!(started_job(&result.content), None, "{}", result.content);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_kept_command_is_stopped_after_long_silence_only() {
        let (tool, tx, process) = foreground(Some(true));
        let result = tool
            .execute(r#"{"command":"build","timeout":5}"#, &ctx(Path::new(".")))
            .await;
        let id = started_job(&result.content).unwrap().to_owned();
        let (asked_for, _asked_tx, asked_process) = poll_job().await;
        // Longer than the limit in total, but never silent for that long.
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_secs(25 * 60)).await;
            tx.send(out("tick\n")).unwrap();
        }
        tokio::time::sleep(Duration::from_secs(29 * 60)).await;
        assert!(!process.finish.is_cancelled(), "it was still printing");
        tokio::time::sleep(Duration::from_secs(2 * 60)).await;
        assert!(process.finish.is_cancelled());
        assert!(
            !asked_process.finish.is_cancelled(),
            "a bash_start job has no silence limit"
        );
        let completion = observe_completion(&id).unwrap().await;
        assert!(completion.killed && completion.stopped_idle);
        let notice = completion.notification_within(4000).unwrap();
        assert!(notice.contains("wrote nothing for 30 minutes"), "{notice}");
        let polled = BashPollTool
            .execute(
                &format!(r#"{{"job_id":"{id}","wait_ms":0}}"#),
                &ctx(Path::new(".")),
            )
            .await;
        assert!(
            polled.content.contains("wrote nothing for 30 minutes")
                && polled.content.ends_with("status: killed"),
            "{}",
            polled.content
        );
        drop_job(&asked_for).await.unwrap();
    }

    /// The shell ended and what it started still holds the pipe, as `server &` does.
    struct LeftServer(PollProcess, tokio_util::sync::CancellationToken);

    #[async_trait]
    impl Process for LeftServer {
        async fn next_chunk(&self) -> Option<Chunk> {
            tokio::select! {
                _ = self.1.cancelled() => None,
                chunk = self.0.next_chunk() => match chunk {
                    None => { self.1.cancelled().await; None }
                    chunk => chunk,
                },
            }
        }
        async fn wait(&self) -> Result<Exit, String> {
            self.0.wait().await
        }
        async fn kill(&self) {
            self.1.cancel();
        }
        async fn signal_background(&self, _shell_exited: bool) -> bool {
            self.1.cancel();
            true
        }
    }

    /// The silence limit holds for the server too: nobody else would ever stop it.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_silent_server_left_by_a_kept_command_is_stopped_as_well() {
        let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let shell_ended = tokio_util::sync::CancellationToken::new();
        let stopped = tokio_util::sync::CancellationToken::new();
        let process: Arc<dyn Process> = Arc::new(LeftServer(
            PollProcess {
                chunks: tokio::sync::Mutex::new(rx),
                finish: shell_ended.clone(),
            },
            stopped.clone(),
        ));
        let (_, _, unused) = foreground(None);
        let world: Arc<dyn Shell> = Arc::new(PollWorld(unused));
        let id = register(
            process,
            &world,
            "server &",
            EarlyOutput::default(),
            tokio::time::Instant::now(),
            0,
            Some(TIMED_OUT_IDLE_LIMIT),
        );
        shell_ended.cancel();
        tokio::time::sleep(Duration::from_secs(29 * 60)).await;
        assert!(!stopped.is_cancelled());
        tokio::time::sleep(Duration::from_secs(2 * 60)).await;
        assert!(stopped.is_cancelled());
        observe_completion(&id).unwrap().await;
    }

    #[test]
    fn only_the_head_of_a_result_names_a_job() {
        assert_eq!(started_job(&adopted_receipt("bg-7", 60, "")), Some("bg-7"));
        for text in [
            "Started background job bg-7.",
            "log: Started background job bg-7. Collect output with bash_poll x",
            "Started background job a b. Collect output with bash_poll x",
        ] {
            assert_eq!(started_job(text), None, "{text}");
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn wrapped_status_note_is_delivered_once_outside_the_poll_preview() {
        for available in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let tool: Box<dyn Tool> = if available {
                Box::new(BashPollTool::with_output_preview(Arc::new(
                    crate::tools::ArtifactStore::new(d.path()),
                )))
            } else {
                Box::new(BashPollTool)
            };
            let (id, tx, process) = poll_job_for("cargo test | tail -10").await;
            tx.send(Chunk::Stdout(b"first\nlast\n".to_vec())).unwrap();
            tokio::task::yield_now().await;
            // Rejected arguments consume neither the note nor the output cursor.
            let invalid = json!({"job_id":id,"wait_ms":0,"output_tail_lines":0}).to_string();
            assert!(tool.execute(&invalid, &ctx(d.path())).await.is_error);
            let mut args = json!({"job_id":id,"wait_ms":0});
            if available {
                args["output_tail_lines"] = json!(1);
            }
            let first = tool.execute(&args.to_string(), &ctx(d.path())).await;
            assert!(!first.is_error);
            assert!(
                first.content.contains("last\nstatus: running"),
                "{}",
                first.content
            );
            assert_eq!(
                first
                    .content
                    .matches(super::super::exit_diagnostic::MARKER)
                    .count(),
                1
            );
            assert_eq!(first.content.contains("output_tail_lines"), available);
            if available {
                let files: Vec<_> = std::fs::read_dir(d.path())
                    .unwrap()
                    .map(|e| e.unwrap())
                    .filter(|e| e.file_name() != ".gitignore")
                    .collect();
                assert_eq!(files.len(), 1);
                let captured = std::fs::read_to_string(files[0].path()).unwrap();
                assert_eq!(captured, "first\nlast\nstatus: running");
            }
            let next = tool.execute(&args.to_string(), &ctx(d.path())).await;
            assert_eq!(next.content, "status: running");
            process.finish.cancel();
            drop(tx);
            let (remaining, status) = drain(&id).await;
            assert_eq!(status, Status::Exited(0));
            assert!(!remaining.contains(super::super::exit_diagnostic::MARKER));
            assert!(
                poll(&id).is_err(),
                "terminal collection still removes the job"
            );
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn completion_observation_does_not_consume_output_or_depend_on_poll_store() {
        let (id, process) = auth_job(
            vec![Chunk::Stdout(b"preserved output".to_vec())],
            Exit {
                code: Some(0),
                signal: None,
            },
        )
        .await;
        let observer = observe_completion(&id).expect("registered job");
        process.finish.cancel();
        let (output, status) = drain(&id).await;
        assert_eq!(status, Status::Exited(0));
        // The observer was subscribed before poll removed the job.
        assert_eq!(observer.await.exit_code, Some(0));
        assert_eq!(output, "preserved output");
        assert!(observe_completion(&id).is_none());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn completion_waits_for_lingering_children_and_leaves_output_for_poll() {
        let process = Arc::new(LingeringProcess {
            exit: tokio_util::sync::CancellationToken::new(),
            close_output: tokio_util::sync::CancellationToken::new(),
        });
        let world: Arc<dyn Shell> = Arc::new(TimedPollWorld(process.clone(), Duration::ZERO));
        let id = start(&world, "build", &ctx(Path::new("."))).await.unwrap();
        let mut observer = observe_completion(&id).unwrap();
        process.exit.cancel();
        assert!(
            tokio::time::timeout(Duration::from_millis(500), &mut observer)
                .await
                .is_err()
        );
        process.close_output.cancel();
        assert_eq!(observer.await.exit_code, Some(0));
        assert_eq!(drain(&id).await.1, Status::Exited(0));
    }

    #[derive(Clone, Default)]
    struct TimingCapture(Arc<Mutex<Vec<serde_json::Map<String, Value>>>>);

    struct TimingFields<'a>(&'a mut serde_json::Map<String, Value>);

    impl tracing::field::Visit for TimingFields<'_> {
        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.0.insert(field.name().into(), json!(value));
        }
        fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
            self.0.insert(field.name().into(), json!(value));
        }
        fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
            self.0.insert(field.name().into(), json!(value));
        }
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.insert(field.name().into(), json!(value));
        }
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0
                .insert(field.name().into(), json!(format!("{value:?}")));
        }
    }

    impl tracing::Subscriber for TimingCapture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = serde_json::Map::new();
            fields.insert("level".into(), json!(event.metadata().level().as_str()));
            event.record(&mut TimingFields(&mut fields));
            self.0.lock().unwrap().push(fields);
        }
    }

    struct TimedPollWorld(Arc<dyn Process>, Duration);

    #[async_trait]
    impl Shell for TimedPollWorld {
        fn describe(&self) -> String {
            "scripted delayed spawn".into()
        }
        async fn spawn(
            &self,
            _: &str,
            _: &SpawnOptions,
        ) -> Result<Arc<dyn Process>, crate::world::SpawnError> {
            tokio::time::sleep(self.1).await;
            Ok(self.0.clone())
        }
    }

    struct TimedRejectedWorld(bool);

    #[async_trait]
    impl Shell for TimedRejectedWorld {
        fn describe(&self) -> String {
            "scripted rejected spawn".into()
        }
        async fn spawn(
            &self,
            _: &str,
            _: &SpawnOptions,
        ) -> Result<Arc<dyn Process>, crate::world::SpawnError> {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Err(if self.0 {
                crate::world::SpawnError::Unsupported("PRIVATE_SPAWN_ERROR".into())
            } else {
                crate::world::SpawnError::Failed("PRIVATE_SPAWN_ERROR".into())
            })
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn rejected_spawn_timing_does_not_log_commands_paths_or_error_text() {
        let capture = TimingCapture::default();
        async {
            for unsupported in [true, false] {
                let world: Arc<dyn Shell> = Arc::new(TimedRejectedWorld(unsupported));
                let error = start(&world, "PRIVATE_COMMAND", &ctx(Path::new("PRIVATE_CWD")))
                    .await
                    .unwrap_err();
                assert_eq!(
                    error,
                    if unsupported {
                        "PRIVATE_SPAWN_ERROR"
                    } else {
                        "bash_start: PRIVATE_SPAWN_ERROR"
                    }
                );
            }
        }
        .with_subscriber(capture.clone())
        .await;
        let events = capture.0.lock().unwrap();
        assert_eq!(events.len(), 2);
        for event in events.iter() {
            assert_eq!(event["message"], "background_job_start_failed");
            assert_eq!(event["level"], "INFO");
            assert_eq!(event["spawn_ms"], 30);
            assert!(!event.contains_key("job_id"));
        }
        assert_eq!(events[0]["outcome"], "unsupported");
        assert_eq!(events[1]["outcome"], "failed");
        assert!(!serde_json::to_string(&*events)
            .unwrap()
            .contains("PRIVATE_"));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn timing_logs_separate_spawn_runtime_and_poll_wait_without_logging_content() {
        let capture = TimingCapture::default();
        let id = async {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let process = Arc::new(PollProcess {
                chunks: tokio::sync::Mutex::new(rx),
                finish: tokio_util::sync::CancellationToken::new(),
            });
            let world: Arc<dyn Shell> =
                Arc::new(TimedPollWorld(process.clone(), Duration::from_millis(100)));
            let id = start(&world, "PRIVATE_COMMAND", &ctx(Path::new("PRIVATE_CWD")))
                .await
                .unwrap();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                tx.send(Chunk::Stdout(b"PRIVATE_OUTPUT\n".to_vec()))
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(300)).await;
                process.finish.cancel();
            });
            let args = json!({"job_id": id, "wait_ms": 60000, "wait_until": "output"}).to_string();
            let first = BashPollTool.execute(&args, &ctx(Path::new("."))).await;
            assert_eq!(first.content, "PRIVATE_OUTPUT\nstatus: running");
            let second = BashPollTool.execute(&args, &ctx(Path::new("."))).await;
            assert_eq!(second.content, "status: exited (code 0)");
            id
        }
        .with_subscriber(capture.clone())
        .await;
        let events = capture.0.lock().unwrap();
        let find = |message: &str| events.iter().find(|e| e["message"] == message).unwrap();
        assert_eq!(find("background_job_started")["spawn_ms"], 100);
        let exit = find("background_job_exited");
        assert_eq!(exit["observed_runtime_ms"], 500);
        assert_eq!(exit["exit_code"], 0);
        assert_eq!(exit["kill_requested"], false);
        let finished = find("background_job_finished");
        assert_eq!(finished["job_elapsed_ms"], 500);
        assert_eq!(finished["post_exit_ms"], 0);
        let polls: Vec<_> = events
            .iter()
            .filter(|e| e["message"] == "background_poll_wait_finished")
            .collect();
        assert_eq!(polls.len(), 2);
        let starts: Vec<_> = events
            .iter()
            .filter(|e| e["message"] == "background_poll_wait_started")
            .collect();
        assert_eq!(starts.len(), polls.len());
        for (start, end) in starts.iter().zip(&polls) {
            assert_eq!(start["level"], "INFO");
            assert_eq!(start["wait_id"], end["wait_id"]);
            assert_eq!(end["level"], "INFO");
        }

        assert_eq!(polls[0]["outcome"], "output");
        assert_eq!(polls[0]["waited_ms"], 200);
        assert_eq!(polls[1]["outcome"], "finished");
        assert_eq!(polls[1]["waited_ms"], 300);
        for event in events.iter() {
            assert_eq!(event["job_id"], id);
            assert_eq!(event["pid"], std::process::id());
        }
        let serialized = serde_json::to_string(&*events).unwrap();
        assert!(
            !serialized.contains("PRIVATE_"),
            "commands, paths and output must stay out of timing logs"
        );
    }

    struct LingeringProcess {
        exit: tokio_util::sync::CancellationToken,
        close_output: tokio_util::sync::CancellationToken,
    }

    #[async_trait]
    impl Process for LingeringProcess {
        async fn next_chunk(&self) -> Option<Chunk> {
            self.close_output.cancelled().await;
            None
        }
        async fn wait(&self) -> Result<Exit, String> {
            self.exit.cancelled().await;
            Ok(Exit {
                code: Some(0),
                signal: None,
            })
        }
        async fn signal_background(&self, _shell_exited: bool) -> bool {
            self.kill().await;
            true
        }

        async fn kill(&self) {
            self.exit.cancel();
            self.close_output.cancel();
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn timing_logs_do_not_count_lingering_output_as_process_runtime() {
        let capture = TimingCapture::default();
        async {
            let process = Arc::new(LingeringProcess {
                exit: tokio_util::sync::CancellationToken::new(),
                close_output: tokio_util::sync::CancellationToken::new(),
            });
            let world: Arc<dyn Shell> = Arc::new(TimedPollWorld(process.clone(), Duration::ZERO));
            let id = start(&world, "build", &ctx(Path::new("."))).await.unwrap();
            let started = tokio::time::Instant::now();
            tokio::spawn(async move {
                tokio::time::sleep_until(started + Duration::from_millis(100)).await;
                process.exit.cancel();
                tokio::time::sleep_until(started + Duration::from_millis(700)).await;
                process.close_output.cancel();
            });
            assert_eq!(drain(&id).await.1, Status::Exited(0));
        }
        .with_subscriber(capture.clone())
        .await;
        let events = capture.0.lock().unwrap();
        let exit = events
            .iter()
            .find(|e| e["message"] == "background_job_exited")
            .unwrap();
        let finished = events
            .iter()
            .find(|e| e["message"] == "background_job_finished")
            .unwrap();
        assert_eq!(exit["observed_runtime_ms"], 100);
        assert_eq!(finished["job_elapsed_ms"], 700);
        assert_eq!(finished["post_exit_ms"], 600);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn timing_logs_cover_timeout_cancel_and_dropped_wait_without_stopping_the_job() {
        let capture = TimingCapture::default();
        async {
            let (id, _tx, process) = poll_job().await;
            let context = ctx(Path::new("."));
            wait_for_poll(&id, 20, PollWaitUntil::Exit, &context)
                .await
                .unwrap();
            let cancel = context.cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                cancel.cancel();
            });
            assert!(wait_for_poll(&id, 1000, PollWaitUntil::Exit, &context)
                .await
                .is_err());
            let fresh = ctx(Path::new("."));
            let mut pending = Box::pin(wait_for_poll(&id, 10000, PollWaitUntil::Exit, &fresh));
            tokio::select! {
                _ = &mut pending => panic!("the silent job should still be running"),
                _ = tokio::time::sleep(Duration::from_millis(75)) => {}
            }
            drop(pending);
            assert!(
                !process.finish.is_cancelled(),
                "timing observers must not stop the job"
            );
            assert!(
                wait_for_poll("PRIVATE_INVALID_JOB", 1000, PollWaitUntil::Exit, &fresh)
                    .await
                    .is_err()
            );
            kill(&id).unwrap();
            assert_eq!(drain(&id).await.1, Status::Killed);
        }
        .with_subscriber(capture.clone())
        .await;
        let events = capture.0.lock().unwrap();
        let polls: Vec<_> = events
            .iter()
            .filter(|e| e["message"] == "background_poll_wait_finished")
            .collect();
        assert_eq!(polls.len(), 3);
        for (event, reason, elapsed) in [
            (polls[0], "deadline", 20),
            (polls[1], "cancelled", 100),
            (polls[2], "abandoned", 75),
        ] {
            assert_eq!(event["level"], "INFO");
            assert_eq!(event["outcome"], reason);
            assert_eq!(event["waited_ms"], elapsed);
        }
        assert!(!serde_json::to_string(&*events)
            .unwrap()
            .contains("PRIVATE_INVALID_JOB"));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn concurrent_poll_waits_are_clamped_and_have_paired_info_records() {
        let capture = TimingCapture::default();
        async {
            let mut jobs = Vec::new();
            for _ in 0..4 {
                jobs.push(poll_job().await);
            }
            let started = tokio::time::Instant::now();
            let waits = jobs.iter().map(|(id, _, _)| async move {
                let context = ctx(Path::new("PRIVATE_CWD"));
                wait_for_poll(id, MAX_POLL_WAIT_MS * 2, PollWaitUntil::Exit, &context)
                    .await
                    .unwrap();
            });
            futures::future::join_all(waits).await;
            assert_eq!(started.elapsed(), Duration::from_millis(MAX_POLL_WAIT_MS));
            for (id, _, _) in jobs {
                kill(&id).unwrap();
                let _ = drain(&id).await;
            }
        }
        .with_subscriber(capture.clone())
        .await;
        let events = capture.0.lock().unwrap();
        let starts: Vec<_> = events
            .iter()
            .filter(|e| e["message"] == "background_poll_wait_started")
            .collect();
        let ends: Vec<_> = events
            .iter()
            .filter(|e| e["message"] == "background_poll_wait_finished")
            .collect();
        assert_eq!(starts.len(), 4);
        assert_eq!(ends.len(), 4);
        for start in starts {
            let end = ends
                .iter()
                .find(|end| end["wait_id"] == start["wait_id"])
                .unwrap();
            assert_eq!(start["effective_wait_ms"], MAX_POLL_WAIT_MS);
            assert_eq!(start["requested_wait_ms"], MAX_POLL_WAIT_MS * 2);
            assert_eq!(end["outcome"], "deadline");
            assert_eq!(end["waited_ms"], MAX_POLL_WAIT_MS);
            assert_eq!(end["level"], "INFO");
        }
        assert!(!serde_json::to_string(&*events)
            .unwrap()
            .contains("PRIVATE_"));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_waiting_poll_returns_early_on_output_then_on_exit() {
        let (id, tx, process) = poll_job().await;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            tx.send(Chunk::Stdout(b"compiled module\n".to_vec()))
                .unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            process.finish.cancel();
        });
        let args = json!({"job_id": id, "wait_ms": 60000, "wait_until": "output"}).to_string();
        let started = tokio::time::Instant::now();
        let first = BashPollTool.execute(&args, &ctx(Path::new("."))).await;
        assert!(!first.is_error, "{}", first.content);
        assert!(first.content.contains("compiled module"));
        assert!(first.content.ends_with("status: running"));
        assert_eq!(started.elapsed(), Duration::from_millis(200));
        let second = BashPollTool.execute(&args, &ctx(Path::new("."))).await;
        assert!(!second.is_error, "{}", second.content);
        assert!(
            !second.content.contains("compiled module"),
            "output is incremental"
        );
        assert!(second.content.ends_with("status: exited (code 0)"));
        assert_eq!(started.elapsed(), Duration::from_millis(500));
        assert!(poll(&id).is_err(), "a collected terminal job is reaped");
    }

    /// An over-ceiling `wait_ms` on a job that has ALREADY EXITED must keep the status as
    /// the last NON-EMPTY line. `background_exit_code` scans backward for it, so a trailing
    /// clamp note does not void the exit receipt; the note simply follows the status line.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn over_ceiling_wait_on_an_exited_job_keeps_the_status_line_last() {
        let (id, tx, process) = poll_job().await;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            tx.send(Chunk::Stdout(b"done\n".to_vec())).unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            process.finish.cancel();
        });
        // Let the job finish before the over-ceiling poll lands.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let args = json!({"job_id": id, "wait_ms": u64::MAX}).to_string();
        let result = BashPollTool.execute(&args, &ctx(Path::new("."))).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(
            result
                .content
                .contains(&format!("clamped to {MAX_POLL_WAIT_MS}ms")),
            "over-ceiling wait must surface the clamp: {}",
            result.content
        );
        assert_eq!(
            result.content.lines().rev().find(|l| !l.trim().is_empty()),
            Some("status: exited (code 0)"),
            "status must remain the last non-empty line: {}",
            result.content
        );
    }

    /// The receipt is read by every host; how to wait is the host policy's call,
    /// so a notified job's receipt names no wait for the model to copy.
    #[tokio::test]
    async fn a_notified_start_leaves_the_wait_to_the_host_policy() {
        let dir = tempfile::tempdir().unwrap();
        let started = BashStartTool::default()
            .execute(&json!({"command":"true"}).to_string(), &ctx(dir.path()))
            .await;
        assert!(!started.is_error, "{}", started.content);
        let id = started
            .content
            .strip_prefix("Started background job ")
            .and_then(|rest| rest.split_once(". Collect output with bash_poll "))
            .map(|(id, _)| id.to_owned())
            .expect("prefix parsed by the coding runtime");
        assert!(!started.content.contains("wait_ms"), "{}", started.content);
        assert!(started.content.contains("does not end the task"));
        // Bundles without a completion policy still learn to wait for the job.
        assert!(started
            .content
            .contains("Unless the host says it resumes you"));
        let _ = BashKillTool
            .execute(&json!({"job_id":id}).to_string(), &ctx(dir.path()))
            .await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_manual_start_receipt_distinguishes_progress_output_and_completion() {
        let dir = tempfile::tempdir().unwrap();
        let context = ctx(dir.path());
        let started = BashStartTool::default()
            .execute(
                &json!({"command":"true","notify_on_exit":false}).to_string(),
                &context,
            )
            .await;
        assert!(!started.is_error, "{}", started.content);
        let (_, poll) = started
            .content
            .split_once("Collect output with bash_poll ")
            .unwrap();
        let (_, examples) = poll.split_once("For current progress, use ").unwrap();
        let (now, rest) = examples
            .split_once(" once. To wait for completion, use ")
            .unwrap();
        let (wait, guidance) = rest.split_once(". ").unwrap();
        let immediate: PollArgs = serde_json::from_str(now).unwrap();
        let parsed: PollArgs = serde_json::from_str(wait).unwrap();
        assert_eq!(immediate.job_id, parsed.job_id);
        assert_eq!(immediate.wait_ms, Some(0));
        assert_eq!(parsed.wait_ms, Some(MAX_POLL_WAIT_MS));
        assert!(matches!(parsed.wait_until, PollWaitUntil::Exit));
        assert!(guidance.contains(r#"wait_until="output""#));
        let _ = BashKillTool
            .execute(&json!({"job_id":parsed.job_id}).to_string(), &context)
            .await;
    }

    #[test]
    fn background_notifications_default_on_with_explicit_opt_out() {
        let default: StartArgs = serde_json::from_value(json!({"command":"build"})).unwrap();
        let manual: StartArgs =
            serde_json::from_value(json!({"command":"watch", "notify_on_exit":false})).unwrap();
        assert!(default.notify_on_exit);
        assert!(!manual.notify_on_exit);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn default_poll_collects_output_until_exit() {
        let (id, tx, process) = poll_job().await;
        tokio::spawn(async move {
            for chunk in [b"first\n".to_vec(), b"second\n".to_vec()] {
                tokio::time::sleep(Duration::from_millis(200)).await;
                tx.send(Chunk::Stdout(chunk)).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            process.finish.cancel();
        });
        let started = tokio::time::Instant::now();
        let result = BashPollTool
            .execute(
                &json!({"job_id": id, "wait_ms": 60000}).to_string(),
                &ctx(Path::new(".")),
            )
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(result.content, "first\nsecond\nstatus: exited (code 0)");
        assert_eq!(started.elapsed(), Duration::from_millis(700));
        assert!(poll(&id).is_err());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn collecting_poll_deadline_preserves_running_job_and_incremental_output() {
        let (id, tx, process) = poll_job().await;
        tx.send(Chunk::Stdout(b"building\n".to_vec())).unwrap();
        let started = tokio::time::Instant::now();
        let result = BashPollTool
            .execute(
                &json!({"job_id": id, "wait_ms": 1000}).to_string(),
                &ctx(Path::new(".")),
            )
            .await;
        assert_eq!(result.content, "building\nstatus: running");
        assert_eq!(started.elapsed(), Duration::from_millis(1000));
        assert!(!process.finish.is_cancelled());
        let next = BashPollTool
            .execute(
                &json!({"job_id": id, "wait_ms": 0}).to_string(),
                &ctx(Path::new(".")),
            )
            .await;
        assert_eq!(next.content, "status: running");
        kill(&id).unwrap();
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn poll_wait_is_bounded_and_does_not_stop_a_silent_job() {
        let (id, _tx, process) = poll_job().await;
        for (args, expected_ms, expect_clamp_note) in [
            (json!({"job_id": id}), 10000, false),
            (json!({"job_id": id, "wait_ms": null}), 10000, false),
            (json!({"job_id": id, "wait_ms": 0}), 0, false),
            (
                json!({"job_id": id, "wait_ms": MAX_POLL_WAIT_MS}),
                MAX_POLL_WAIT_MS,
                false,
            ),
            // Over-ceiling: the wait is clamped AND the clamp is surfaced (no silent
            // downgrade — the model must know its request was cut, or it re-sends it).
            (
                json!({"job_id": id, "wait_ms": u64::MAX}),
                MAX_POLL_WAIT_MS,
                true,
            ),
        ] {
            let started = tokio::time::Instant::now();
            let result = BashPollTool
                .execute(&args.to_string(), &ctx(Path::new(".")))
                .await;
            assert!(!result.is_error, "{}", result.content);
            if expect_clamp_note {
                assert!(
                    result
                        .content
                        .contains(&format!("clamped to {MAX_POLL_WAIT_MS}ms")),
                    "over-ceiling wait must surface the clamp: {}",
                    result.content
                );
                assert_eq!(
                    result.content.lines().last(),
                    Some("status: running"),
                    "status must remain the last non-empty line: {}",
                    result.content
                );
            } else {
                assert_eq!(result.content, "status: running");
            }
            assert_eq!(started.elapsed(), Duration::from_millis(expected_ms));
            assert!(
                !process.finish.is_cancelled(),
                "a poll timeout must not kill the build"
            );
        }
        kill(&id).unwrap();
        assert_eq!(drain(&id).await.1, Status::Killed);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn cancelling_a_poll_preserves_the_job_and_unread_output() {
        let (id, tx, process) = poll_job().await;
        let context = ctx(Path::new("."));
        let cancel = context.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel();
        });
        let args = json!({"job_id": id}).to_string();
        let started = tokio::time::Instant::now();
        let result = BashPollTool.execute(&args, &context).await;
        assert!(result.is_error);
        assert!(result.content.contains("wait cancelled"));
        assert_eq!(started.elapsed(), Duration::from_millis(100));
        assert!(!process.finish.is_cancelled());
        tx.send(Chunk::Stdout(b"still building\n".to_vec()))
            .unwrap();
        // Even a pre-cancelled poll must not consume this chunk.
        assert!(BashPollTool.execute(&args, &context).await.is_error);
        let output = BashPollTool.execute(&args, &ctx(Path::new("."))).await;
        assert!(output.content.contains("still building"));
        kill(&id).unwrap();
        assert_eq!(drain(&id).await.1, Status::Killed);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_missing_job_poll_fails_without_waiting() {
        let started = tokio::time::Instant::now();
        let result = BashPollTool
            .execute(
                r#"{"job_id":"bg-never-started","wait_ms":60000}"#,
                &ctx(Path::new(".")),
            )
            .await;
        assert!(result.is_error);
        assert!(result.content.contains("no background job"));
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn git_auth_hint_survives_split_stderr_and_earlier_truncated_polls() {
        use crate::world::Chunk;
        let (id, process) = auth_job(
            vec![
                Chunk::Stderr([vec![b'z'; 32 * 1024], vec![b'\n']].concat()),
                Chunk::Stderr(b"fatal: could not read User".to_vec()),
                Chunk::Stderr(
                    b"name for 'https://example.com': terminal prompts disabled\n".to_vec(),
                ),
                Chunk::Stdout(vec![b'x'; MAX_OUTPUT_BYTES + 100]),
            ],
            Exit {
                code: Some(128),
                signal: None,
            },
        )
        .await;
        let early = poll(&id).unwrap();
        assert!(early.truncated);
        assert_eq!(early.status, Status::Running);
        assert!(!early.text.contains("[hint]"));
        process.finish.cancel();
        let (text, status) = drain(&id).await;
        assert_eq!(status, Status::Exited(128));
        assert_eq!(text.matches("[hint]").count(), 1, "{text}");
        assert!(text.contains("Git credential"), "{text}");
        assert!(poll(&id).is_err(), "a finished job is reaped");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn ssh_auth_hint_survives_split_background_stderr() {
        use crate::world::Chunk;
        let (id, process) = auth_job(
            vec![
                Chunk::Stderr(b"git@example.com: Permission denied (public".to_vec()),
                Chunk::Stderr(b"key).\nfatal: Could not read from remote ".to_vec()),
                Chunk::Stderr(b"repository.\n".to_vec()),
            ],
            Exit {
                code: Some(128),
                signal: None,
            },
        )
        .await;
        process.finish.cancel();
        let (text, status) = drain(&id).await;
        assert_eq!(status, Status::Exited(128));
        assert_eq!(text.matches("[hint]").count(), 1);
        assert!(text.contains("git-auth status"));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn background_git_auth_hints_require_stderr_and_a_known_failed_exit() {
        use crate::world::Chunk;
        let diagnostic = b"fatal: Authentication failed for 'https://example.com/repo.git'\n";
        for (chunk, exit, cancelled) in [
            (
                Chunk::Stdout(diagnostic.to_vec()),
                Exit {
                    code: Some(128),
                    signal: None,
                },
                false,
            ),
            (
                Chunk::Stderr(b"Authentication failed\n".to_vec()),
                Exit {
                    code: Some(1),
                    signal: None,
                },
                false,
            ),
            (
                Chunk::Stderr(diagnostic.to_vec()),
                Exit {
                    code: Some(0),
                    signal: None,
                },
                false,
            ),
            (
                Chunk::Stderr(diagnostic.to_vec()),
                Exit {
                    code: None,
                    signal: Some(9),
                },
                false,
            ),
            (
                Chunk::Stderr(diagnostic.to_vec()),
                Exit {
                    code: None,
                    signal: None,
                },
                false,
            ),
            (
                Chunk::Stderr(diagnostic.to_vec()),
                Exit {
                    code: Some(128),
                    signal: None,
                },
                true,
            ),
        ] {
            let (id, process) = auth_job(vec![chunk], exit).await;
            let early = poll(&id).unwrap();
            assert!(!early.text.contains("[hint]"));
            if cancelled {
                kill(&id).unwrap();
            } else {
                process.finish.cancel();
            }
            let (text, status) = drain(&id).await;
            assert!(!text.contains("[hint]"), "{status:?}: {text}");
            assert_eq!(
                status,
                if cancelled {
                    Status::Killed
                } else {
                    Status::Exited(exit.code_or_signal())
                }
            );
        }
    }

    #[tokio::test]
    async fn start_survives_the_call_and_poll_collects_output_then_exit() {
        let d = tempfile::tempdir().unwrap();
        let id = start(&local(), "printf 'hello-bg\\n'", &ctx(d.path()))
            .await
            .unwrap();
        let (out, status) = drain(&id).await;
        assert!(out.contains("hello-bg"), "output was {out:?}");
        assert_eq!(status, Status::Exited(0));
    }

    #[tokio::test]
    async fn nonzero_exit_code_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let id = start(&local(), "exit 7", &ctx(d.path())).await.unwrap();
        let (_out, status) = drain(&id).await;
        assert_eq!(status, Status::Exited(7));
    }

    #[tokio::test]
    async fn kill_stops_a_long_running_job() {
        let d = tempfile::tempdir().unwrap();
        let id = start(&local(), "sleep 30", &ctx(d.path())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await; // let the shell come up
        kill(&id).unwrap();
        let (_out, status) = drain(&id).await;
        assert_eq!(status, Status::Killed);
    }

    #[tokio::test]
    async fn poll_unknown_job_is_an_error() {
        assert!(poll("bg-does-not-exist").is_err());
    }

    /// A grandchild that inherits stdout (`daemon &`) must NOT hang the job forever: the
    /// shell exits, the grace elapses, and the status finalizes to Exited.
    #[tokio::test]
    async fn grandchild_holding_pipe_does_not_hang_the_job() {
        let d = tempfile::tempdir().unwrap();
        // `sleep 5` inherits stdout and outlives the shell, which exits right after echo.
        let id = start(&local(), "sleep 5 & echo launched", &ctx(d.path()))
            .await
            .unwrap();
        let (out, status) = drain(&id).await;
        assert!(out.contains("launched"), "output was {out:?}");
        assert_eq!(status, Status::Exited(0), "must not stay Running forever");
    }

    /// What the shell left running survives it, keeps reporting through the job, and the
    /// job stays until it is done — rather than the pipe closing under it and its next
    /// write killing it.
    #[tokio::test]
    async fn what_a_job_left_running_keeps_writing_through_it() {
        let d = tempfile::tempdir().unwrap();
        let marker = d.path().join("survived");
        let command = format!(
            "(sleep 0.6; echo later && touch '{}') & echo launched",
            marker.display()
        );
        let id = start(&local(), &command, &ctx(d.path())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let first = poll(&id).unwrap();
        assert!(first.text.contains("launched"), "{:?}", first.text);
        assert_eq!(first.status, Status::Exited(0));
        assert!(
            first.left_running,
            "the shell's child still holds the output"
        );
        assert!(poll_status_line(&first).contains("bash_kill"));
        let mut later = String::new();
        for _ in 0..100 {
            match poll(&id) {
                Ok(r) => {
                    later.push_str(&r.text);
                    if !r.left_running {
                        break;
                    }
                }
                Err(_) => break,
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(later.contains("later"), "{later:?}");
        assert!(marker.exists(), "the child died writing to its output");
        assert!(poll(&id).is_err(), "reaped once nothing is left running");
    }

    /// `bash_kill` still reaches what the shell left running after it exited.
    #[tokio::test]
    async fn kill_reaches_what_an_exited_job_left_running() {
        let d = tempfile::tempdir().unwrap();
        let pidfile = d.path().join("pid");
        let command = format!(
            "sleep 30 & echo $! > '{}'; echo launched",
            pidfile.display()
        );
        let id = start(&local(), &command, &ctx(d.path())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let r = poll(&id).unwrap();
        assert!(r.left_running);
        let message = kill(&id).unwrap();
        assert!(message.contains("Requested a stop"), "{message}");
        let (_out, status) = drain(&id).await;
        assert_eq!(status, Status::Exited(0));
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Reparented to init once its shell went, so give init a moment to reap it.
        let mut alive = true;
        for _ in 0..40 {
            alive = unsafe { libc::kill(pid, 0) } == 0;
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!alive, "the backgrounded sleep {pid} outlived bash_kill");
    }

    /// A job that finished with nothing left running is not "stopped" by `bash_kill`.
    #[tokio::test]
    async fn kill_after_a_job_finished_says_so() {
        let d = tempfile::tempdir().unwrap();
        let id = start(&local(), "echo hi", &ctx(d.path())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let message = kill(&id).unwrap();
        assert!(message.contains("could not be signalled"), "{message}");
        assert!(message.contains("exited (code 0)"), "{message}");
        let r = poll(&id).unwrap();
        assert!(r.text.contains("hi"));
    }

    /// Invalid UTF-8 bytes in the middle of output must NOT truncate the stream (the old
    /// line-reader treated the first invalid byte as EOF). Raw-byte reads keep going and the
    /// text after is still delivered (lossily decoded).
    #[tokio::test]
    async fn non_utf8_output_is_not_truncated() {
        let d = tempfile::tempdir().unwrap();
        // 0xFF is invalid UTF-8; "after" follows it.
        let id = start(&local(), r"printf '\377bad\nafter\n'", &ctx(d.path()))
            .await
            .unwrap();
        let (out, status) = drain(&id).await;
        assert!(
            out.contains("after"),
            "text after invalid byte was lost: {out:?}"
        );
        assert_eq!(status, Status::Exited(0));
    }

    /// ANSI/CSI escapes are stripped by the shared sanitizer, not flooded to the model.
    #[tokio::test]
    async fn ansi_escapes_are_sanitized() {
        let d = tempfile::tempdir().unwrap();
        let id = start(&local(), r"printf '\033[31mred\033[0m\n'", &ctx(d.path()))
            .await
            .unwrap();
        let (out, _status) = drain(&id).await;
        assert!(out.contains("red"), "output was {out:?}");
        assert!(!out.contains('\u{1b}'), "escape bytes leaked: {out:?}");
    }

    /// A shell terminated by an external signal reports `128 + signal` (137 for SIGKILL),
    /// not a misleading `-1` and not `Killed` (which is reserved for our own bash_kill).
    #[tokio::test]
    async fn external_signal_reports_128_plus_signal() {
        let d = tempfile::tempdir().unwrap();
        let id = start(&local(), "kill -KILL $$", &ctx(d.path()))
            .await
            .unwrap();
        let (_out, status) = drain(&id).await;
        assert_eq!(status, Status::Exited(137));
    }

    #[test]
    fn buf_since_delivers_increments_and_flags_truncation() {
        let mut b = Buf::default();
        b.append(b"one\n");
        let (bytes, delivered, truncated) = b.since(0);
        assert_eq!(bytes, b"one\n");
        assert_eq!(delivered, 4);
        assert!(!truncated);
        // Nothing new since the cursor.
        let (bytes, _, _) = b.since(delivered);
        assert!(bytes.is_empty());
    }
}

#[cfg(all(test, unix))]
mod output_experiment;

/// The store's public face: the list, one job's detail, and the drop.
///
/// **Its own module, and not the one above.** That one is skipped on
/// Windows (`not(target_os = "windows")`), so a test of the store's public
/// API would never run on the machine most likely to have a background job
/// running at all. These need no real shell — a scripted world stands in for
/// a process — so they run everywhere.
#[cfg(test)]
mod store_tests {
    use super::*;

    /// A process that keeps running until it is told to stop.
    struct Scripted {
        chunks: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<Chunk>>,
        /// The process itself is gone: `wait` returns, but the pipes it left
        /// may still be open — which is the window the reader drains in.
        exited: tokio_util::sync::CancellationToken,
        /// Everything is closed: the pipes end too.
        finish: tokio_util::sync::CancellationToken,
    }

    #[async_trait]
    impl Process for Scripted {
        async fn next_chunk(&self) -> Option<Chunk> {
            let mut chunks = self.chunks.lock().await;
            tokio::select! {
                _ = self.finish.cancelled() => None,
                chunk = chunks.recv() => chunk,
            }
        }

        async fn wait(&self) -> Result<Exit, String> {
            tokio::select! {
                _ = self.exited.cancelled() => {}
                _ = self.finish.cancelled() => {}
            }
            Ok(Exit {
                code: Some(0),
                signal: None,
            })
        }

        async fn signal_background(&self, _shell_exited: bool) -> bool {
            self.kill().await;
            true
        }

        async fn kill(&self) {
            self.exited.cancel();
            self.finish.cancel();
        }
    }

    struct ScriptedWorld(Arc<Scripted>);

    #[async_trait]
    impl Shell for ScriptedWorld {
        fn describe(&self) -> String {
            "scripted job".into()
        }
        async fn spawn(
            &self,
            _: &str,
            _: &SpawnOptions,
        ) -> Result<Arc<dyn Process>, crate::world::SpawnError> {
            Ok(self.0.clone())
        }
    }

    fn ctx() -> ToolContext {
        ToolContext {
            working_dir: std::path::PathBuf::from("."),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    /// A job that stays running, with a handle on its process.
    async fn running_job(
        command: &str,
    ) -> (
        String,
        Arc<Scripted>,
        tokio::sync::mpsc::UnboundedSender<Chunk>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let process = Arc::new(Scripted {
            chunks: tokio::sync::Mutex::new(rx),
            exited: tokio_util::sync::CancellationToken::new(),
            finish: tokio_util::sync::CancellationToken::new(),
        });
        let world: Arc<dyn Shell> = Arc::new(ScriptedWorld(process.clone()));
        let id = start(&world, command, &ctx()).await.unwrap();
        (id, process, tx)
    }

    /// A started job is on the list, with what it is doing and what it was
    /// told to run.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_started_job_is_listed_with_its_command_and_state() {
        let (id, _process, _tx) = running_job("cargo build").await;
        let job = list_jobs()
            .into_iter()
            .find(|job| job.job_id == id)
            .expect("the job is on the list");
        assert_eq!(job.command, "cargo build");
        assert_eq!(job.state, JobState::Running);
        assert!(job.started_at_ms > 0, "a job says when it started");
        drop_job(&id).await.unwrap();
    }

    /// The list is in the order the ids were handed out — the table behind it
    /// is a hash map, which has no order of its own.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn the_list_is_ordered_by_the_ids_the_jobs_were_given() {
        let (first, _p, _t) = running_job("one").await;
        let (second, _p, _t) = running_job("two").await;
        let ids: Vec<String> = list_jobs().into_iter().map(|job| job.job_id).collect();
        let at = |id: &str| {
            ids.iter()
                .position(|seen| seen == id)
                .expect("the job is on the list")
        };
        assert!(at(&first) < at(&second), "the older id comes first");
        drop_job(&first).await.unwrap();
        drop_job(&second).await.unwrap();
    }

    /// A drop stops the tree and takes the job out of the list — both halves,
    /// because a job that was only forgotten would keep its process running
    /// with nobody able to reach it.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn dropping_a_job_stops_its_process_and_takes_it_out_of_the_list() {
        let (id, process, _tx) = running_job("npm run dev").await;
        assert_eq!(drop_job(&id).await.unwrap(), DropOutcome::Dropped);
        assert!(
            !list_jobs().iter().any(|job| job.job_id == id),
            "a dropped job is not on the list any more"
        );
        tokio::time::timeout(Duration::from_secs(5), process.finish.cancelled())
            .await
            .expect("the reader stops the process it was told to stop");
    }

    /// A job that was never there is said so, not silently accepted.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn dropping_a_job_that_is_not_there_says_so() {
        assert!(drop_job("bg-never-started").await.is_none());
    }

    /// The window between the shell exiting and the reader finishing its
    /// drain. Inside it, the job is not finished yet, so a drop must still go
    /// out: a child of the job may still be running and holding the port
    /// while the table says nothing about it.
    ///
    /// **The window is entered for real.** The process is gone but the pipes
    /// it left are open, so the reader waits out its drain and then reports
    /// that something is still running behind the shell — that is the state
    /// the drop has to survive. The test waits for that report rather than
    /// assuming it.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn dropping_a_job_in_the_exit_window_still_stops_the_tree() {
        let (id, process, _tx) = running_job("server &").await;
        // The process is gone; the pipes it left are not.
        process.exited.cancel();
        // Let the reader reach its drain timeout and then move past it, so it
        // reports the leftover. The order matters: the reader has to be
        // waiting on the grace period before the clock moves, or the grace
        // period starts after the clock has already gone past it.
        for _ in 0..1_000 {
            let (finished, left_running) = {
                let guard = store().lock().unwrap();
                let job = guard.get(&id).expect("the job is on the list");
                (
                    job.shared.finished.load(Ordering::Acquire),
                    job.shared.left_running(),
                )
            };
            if left_running {
                assert!(!finished, "the reader has not finished: the window is open");
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::advance(POST_EXIT_DRAIN_GRACE).await;
        }
        let left_running = store()
            .lock()
            .unwrap()
            .get(&id)
            .expect("the job is on the list")
            .shared
            .left_running();
        assert!(
            left_running,
            "the reader reported the leftover: the window is the one under test"
        );
        // The tree is still ours to stop, so the drop must still go out.
        assert_eq!(
            drop_job(&id).await,
            Some(DropOutcome::Dropped),
            "the child is still running, so the tree is still ours to stop"
        );
        // And it really was stopped: the reader's kill reached the tree.
        //
        // **By polling, not by a timeout.** This test runs on a paused clock
        // and has already moved that clock forward past the drain grace, so
        // any wall-clock deadline here would already have expired. And the
        // reader is on its own task: the kill is *queued* when `drop_job`
        // returns, so the test has to let the reader pick it up before it can
        // ask whether the tree was stopped.
        for _ in 0..1_000 {
            if process.finish.is_cancelled() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            process.finish.is_cancelled(),
            "the kill reached the process it was told to stop"
        );
    }

    /// Once the reader releases its process handle, a drop must retain
    /// the record and report that it cannot safely signal the tree.
    ///
    /// **The reader is the one that closes it.** The flag is set by the
    /// reader at the end of its life, so the test lets the reader get there
    /// rather than setting the flag by hand — a hand-set flag would go green
    /// even if the reader stopped setting it.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn dropping_a_finished_job_without_a_safe_handle_keeps_the_record() {
        let (id, process, _tx) = running_job("quick").await;
        // Let the reader finish: the process is gone, and the reader winds
        // down on its own.
        process.finish.cancel();
        for _ in 0..1_000 {
            let (finished, closing) = {
                let guard = store().lock().unwrap();
                let job = guard.get(&id).expect("the job is on the list");
                (
                    job.shared.finished.load(Ordering::Acquire),
                    job.shared.closing.load(Ordering::Acquire),
                )
            };
            if finished && closing {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            store()
                .lock()
                .unwrap()
                .get(&id)
                .expect("the job is on the list")
                .shared
                .closing
                .load(Ordering::Acquire),
            "the reader closed the job itself"
        );
        assert_eq!(
            drop_job(&id).await,
            Some(DropOutcome::Unreachable),
            "the original process handle was released"
        );
        assert_eq!(job_detail(&id).unwrap().command, "quick");
        poll(&id).unwrap();
    }

    /// A job that left a child running still has something to stop.
    ///
    /// The shell is gone but the child it started still holds the pipe, so the
    /// reader is still alive and still listening for the kill — the tree is
    /// still ours to stop, and a drop must say so.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn dropping_a_job_that_left_a_child_running_still_stops_the_tree() {
        let (id, process, _tx) = running_job("server &").await;
        // The shell is gone; the pipes it left are not.
        process.exited.cancel();
        for _ in 0..1_000 {
            let left_running = store()
                .lock()
                .unwrap()
                .get(&id)
                .expect("the job is on the list")
                .shared
                .left_running();
            if left_running {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::advance(POST_EXIT_DRAIN_GRACE).await;
        }
        assert!(
            store()
                .lock()
                .unwrap()
                .get(&id)
                .expect("the job is on the list")
                .shared
                .left_running(),
            "the reader reported the leftover"
        );
        // The reader is alive, so the kill reaches it: something was still
        // running, and something was stopped.
        assert_eq!(
            drop_job(&id).await,
            Some(DropOutcome::Dropped),
            "the child is still running, so the tree is still ours to stop"
        );
    }

    /// The detail is the tail of what the job wrote, and the tail is
    /// **characters**, not bytes: a window that held escape sequences decodes
    /// to fewer characters than its length suggests, and the window widens
    /// until there are enough of them.
    ///
    /// The fixture is escape-dense on purpose — that is the case the widening
    /// exists for. **The escapes come after the words**: the window is taken
    /// from the end, so a window full of escapes is what it sees first, and
    /// only widening brings the words back into it.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_detail_gives_the_last_characters_even_through_escapes() {
        let (id, _process, tx) = running_job("noisy").await;
        // Words first, then a long run of escape sequences: they decode to
        // nothing, so the window that holds them decodes to far fewer
        // characters than the tail asked for.
        let words = "写".repeat(DETAIL_TAIL_CHARS + 100);
        let mut noise = String::new();
        for _ in 0..20_000 {
            noise.push_str("\x1b[31m");
        }
        tx.send(Chunk::Stdout(format!("{words}{noise}").into_bytes()))
            .unwrap();
        wait_for_output(&id).await;
        let detail = job_detail(&id).expect("the job is there");
        assert_eq!(
            detail.output_tail.chars().count(),
            DETAIL_TAIL_CHARS,
            "the tail is the last {DETAIL_TAIL_CHARS} characters"
        );
        assert!(
            detail.output_tail.chars().all(|c| c == '写'),
            "and they are the job's own words, not escape sequences: {:?}",
            detail.output_tail.chars().take(3).collect::<String>()
        );
        drop_job(&id).await.unwrap();
    }

    /// Wait until the reader has taken the output the test sent.
    ///
    /// **Not a single `yield_now`, and not the function under test.** The
    /// reader runs on its own task, so how far the test has yielded when the
    /// chunk lands is the scheduler's business — and asking `job_detail`
    /// whether the output is there would be asking the very function this
    /// file is testing. This waits for the *buffer* to hold the bytes, which
    /// is the fact the reader produces.
    async fn wait_for_output(id: &str) {
        for _ in 0..1_000 {
            let taken = {
                let guard = store().lock().unwrap();
                guard
                    .get(id)
                    .map(|job| job.shared.output.lock().unwrap().total)
                    .unwrap_or(0)
            };
            if taken > 0 {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("the reader never took the output");
    }

    /// The list is an index and carries no output; the detail is where a
    /// job's tail is decoded — which is the reason a person asks about one job
    /// rather than the list.
    ///
    /// **The fixture is not ASCII.** A tail taken on a byte boundary would cut
    /// a multi-byte character in half, so the count that matters is the
    /// character count, not the byte count — and only a fixture that is wider
    /// than one byte per character can tell the two apart.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn the_list_carries_no_output_and_the_detail_does() {
        let (id, _process, tx) = running_job("tail -f log").await;
        // Three bytes per character: a byte-count assertion would pass on a
        // tail that had been cut mid-character.
        let long = "写".repeat(DETAIL_TAIL_CHARS + 4000);
        tx.send(Chunk::Stdout(long.as_bytes().to_vec())).unwrap();
        wait_for_output(&id).await;
        let listed = list_jobs()
            .into_iter()
            .find(|job| job.job_id == id)
            .expect("the job is on the list");
        let detail = job_detail(&id).expect("the job is there");
        assert!(
            listed.output_tail.is_empty(),
            "the list does not decode output"
        );
        assert_eq!(
            detail.output_tail.chars().count(),
            DETAIL_TAIL_CHARS,
            "the detail gives the last {DETAIL_TAIL_CHARS} characters"
        );
        assert!(
            detail.output_tail.chars().all(|c| c == '写'),
            "and it is whole characters, not halves: {:?}",
            detail.output_tail.chars().take(3).collect::<String>()
        );
        assert!(
            !detail.output_tail.starts_with('\u{FFFD}'),
            "and no fragment of a cut character leads it: {:?}",
            detail.output_tail.chars().take(3).collect::<String>()
        );
        // The tail is the *end* of what the job wrote — not just any
        // `DETAIL_TAIL_CHARS` characters. The fixture wrote more than that,
        // so the answer must be the last ones.
        assert_eq!(
            detail.output_tail,
            "写".repeat(DETAIL_TAIL_CHARS),
            "and it is the tail of what landed"
        );
        drop_job(&id).await.unwrap();
    }

    /// A still-running job polled with an EXPLICIT short `wait_ms` that finds NO new
    /// output is the shape of a spin; the result must point the model at the full
    /// wait. The mirror cases stay silent: a poll that returned output, an instant
    /// `wait_ms=0` progress check, and — critically — the DEFAULT wait (omitted /
    /// `null`), so a plain status poll of a quiet job is never prefixed (this is the
    /// case the existing `poll_wait_is_bounded_and_does_not_stop_a_silent_job` pins).
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_short_wait_with_no_new_output_points_at_the_full_wait() {
        let (id, _process, tx) = running_job("long-build").await;
        // First poll consumes the only output and ends running.
        tx.send(Chunk::Stdout(b"building\n".to_vec())).unwrap();
        let first = BashPollTool
            .execute(&json!({"job_id": id, "wait_ms": 1000}).to_string(), &ctx())
            .await;
        assert!(!first.is_error, "{}", first.content);
        assert!(
            !first.content.contains("no new output"),
            "a poll that DID return output gets no backoff note: {}",
            first.content
        );

        // Second poll: still running, no new output, EXPLICIT short wait => nudge.
        let second = BashPollTool
            .execute(&json!({"job_id": id, "wait_ms": 1000}).to_string(), &ctx())
            .await;
        assert!(!second.is_error, "{}", second.content);
        assert!(
            second.content.contains("no new output"),
            "an explicit short wait finding nothing must surface the backoff note: {}",
            second.content
        );
        assert!(
            second
                .content
                .contains(&format!("wait_ms\":{MAX_POLL_WAIT_MS}")),
            "the note must name the full wait: {}",
            second.content
        );

        // An instant check (wait_ms=0) is a deliberate progress read, not a spin.
        let instant = BashPollTool
            .execute(&json!({"job_id": id, "wait_ms": 0}).to_string(), &ctx())
            .await;
        assert!(
            !instant.content.contains("no new output"),
            "a wait_ms=0 progress check gets no backoff note: {}",
            instant.content
        );

        // The DEFAULT wait (wait_ms omitted) on a quiet running job stays silent —
        // this is the regression the tightened condition exists to protect.
        let default_wait = BashPollTool
            .execute(&json!({"job_id": id}).to_string(), &ctx())
            .await;
        assert!(
            !default_wait.content.contains("no new output"),
            "a default-wait status poll of a quiet job gets no backoff note: {}",
            default_wait.content
        );
        drop_job(&id).await.unwrap();
    }
}
