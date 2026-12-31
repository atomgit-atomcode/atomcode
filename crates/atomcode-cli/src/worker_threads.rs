//! How many worker threads this process's Tokio runtime should get.
//!
//! **Why this is not "one per core, always".** Tokio's multi-thread runtime
//! defaults its worker count to the core count. That is the right answer for a
//! *single* instance: one turn runs several tools at once (a bash build next to
//! a file read), and starving that costs real wall-clock time.
//!
//! But several people run several instances at once — one terminal window per
//! project — and each instance is usually sitting in one turn. Measured on a
//! 24-core machine with 8 instances open: 8 × 24 = 192 runnable threads on 24
//! cores, every instance's worker stack (8 MB each) reserved. The scheduling
//! contention is what makes the machine feel slow.
//!
//! So the worker count is **shared out among the instances**: each one takes
//! its fair share of the cores. One instance still gets them all (nothing
//! changes for the common case); eight instances get three each, so the
//! total is still one worker per core.
//!
//! **The share is a snapshot of one moment.** The count is taken at startup,
//! so "one worker per core in total" holds only for the instances that were
//! running *then* — an instance opened later counts the ones already there, so
//! it takes a smaller share than the earlier ones did. The instance that feels
//! it is the last one opened: it arrives to a machine already full, and the
//! core count is divided by a number that includes the instances that are not
//! using their share.
//!
//! **What this does not do.** It does not reduce the memory a long-running
//! session accumulates (the facts the screen keeps drawing from). That is a
//! different problem — see `docs/plans/2026-11-28-multi-instance-memory.md`.
//! This is the thread half: the part that makes the machine *busy* rather than
//! *full*.
//!
//! **Decided once, at startup.** A Tokio runtime's worker count cannot change
//! after it is built, so this is a startup decision by construction — there is
//! no second answer later, and no way to get a different one by asking again.

use std::env;

/// The environment variable that overrides the computed worker count.
///
/// An explicit answer beats a computed one: when someone has measured their
/// own setup, guessing at their machine is not what they asked for. Parsed
/// strictly — a value that is not a positive integer is ignored (and the
/// computed count is used), so a typo in a shell profile cannot silently
/// mean "zero workers".
pub const WORKER_THREADS_ENV: &str = "ATOMCODE_WORKER_THREADS";

/// The floor on worker threads.
///
/// Tokio needs at least two for its work-stealing to mean anything, and one
/// would serialise the very parallelism this exists to preserve. Two is also
/// the smallest count at which a busy instance still overlaps I/O with CPU
/// work.
const MIN_WORKERS: usize = 2;

/// How this process's worker count was decided. Kept for the log line and for
/// the tests; the number itself is all the runtime needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerPlan {
    /// How many workers the runtime gets.
    pub workers: usize,
    /// Why — what the number came from. Printed once at startup so a person
    /// wondering "why is this slow" can see the reason without a debugger.
    pub reason: Reason,
}

/// Where a worker count came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// `ATOMCODE_WORKER_THREADS` said so.
    Explicit,
    /// The cores were split among the instances that are running.
    SharedAmongInstances {
        /// How many instances were found, including this one.
        instances: usize,
        /// How many cores the machine has.
        cores: usize,
    },
    /// This process is a server, so it keeps the whole machine.
    Server,
    /// The instance count could not be determined, so the cores were not shared.
    Unshared,
    /// This invocation runs no agent, so it takes the floor.
    ///
    /// Its own reason because it is not a share and not a fallback: nothing was
    /// asked of the machine and nothing was divided. A local command answers and
    /// exits, so the floor is both all it needs and all it should reserve.
    Local,
    /// The core count could not be determined, so the floor was used.
    ///
    /// Its own reason because the two "we did not share" outcomes are
    /// different numbers: this one is `MIN_WORKERS` (2), the other is every
    /// core. The startup log prints the reason, and one value cannot say which.
    UnknownCores,
}

/// The subcommands that make this process a **server** rather than a client.
///
/// A server answers many clients and may be asked to do real work at any
/// moment, so it keeps every core. A terminal is a client: it holds one turn
/// at a time, so several of them can share.
///
/// The standalone `atomcode-daemon` binary is a separate program and never
/// reaches this code — it builds its own runtime. These are the subcommands of
/// the CLI binary that serve rather than serve-one-person.
///
/// `acp` is one of them: it is the protocol an editor drives, and it answers
/// requests for as long as the editor stays connected — a client that outlives
/// one turn.
const SERVER_SUBCOMMANDS: [&str; 3] = ["daemon", "webui", "acp"];

/// What this invocation is here to do, from the worker count's point of view.
///
/// Decided by the caller from the **parsed** command line, because the command
/// line cannot be read as text: only the parser knows which argument is a
/// subcommand and which is an option's value. Being an enum rather than a
/// pair of flags also means a new subcommand cannot be left unclassified — the
/// match in `main.rs` does not compile until it is decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workload {
    /// A server: it serves every client, so it keeps the whole machine.
    Server,
    /// An invocation that can run an agent: the screen, a headless run, or a
    /// subcommand that drives one. It takes a share of the cores.
    Agent,
    /// An invocation that answers and exits without an agent: `--version`,
    /// `--help`, or a local subcommand that manages state.
    ///
    /// It takes no share, so nobody's share is computed for it — and the
    /// process-table probe behind that computation is never run.
    Local,
}

/// The worker count for this process, read from the environment and the
/// machine.
///
/// The order is: an explicit environment variable wins; then a server keeps
/// the whole machine; then a local command takes the floor; otherwise the
/// cores are split among the running instances. The last fallback — when the
/// instance count cannot be determined — is to **not** share, because a failed
/// probe must never cost someone a working program.
pub fn plan(workload: Workload) -> WorkerPlan {
    let explicit = env::var(WORKER_THREADS_ENV).ok();
    // Harvesting the process table is the expensive part (it enumerates every
    // process on the machine), so it happens only when the answer can change:
    // an explicit count wins outright, a server keeps every core, and a local
    // command takes no share. This is the startup path — `--version` and
    // `atomcode browser status` reach it too.
    let instances = if needs_instance_probe(explicit.as_deref(), workload) {
        running_instances()
    } else {
        None
    };
    plan_for(
        explicit.as_deref(),
        std::thread::available_parallelism().map(|n| n.get()).ok(),
        instances,
        workload,
    )
}

/// Whether the process table has to be read to answer this invocation.
///
/// Only an agent invocation that has no explicit count can change its answer
/// because of it. The two other kinds never look at the number: a server keeps
/// every core whatever it is, and a local command reserves the floor.
fn needs_instance_probe(explicit: Option<&str>, workload: Workload) -> bool {
    match workload {
        Workload::Server | Workload::Local => false,
        Workload::Agent => explicit.and_then(parse_workers).is_none(),
    }
}

/// The same decision, from parts that can be supplied — so the rules can be
/// tested without depending on how many AtomCode processes happen to be
/// running on the machine running the tests.
pub fn plan_for(
    explicit: Option<&str>,
    cores: Option<usize>,
    instances: Option<usize>,
    workload: Workload,
) -> WorkerPlan {
    if let Some(workers) = explicit.and_then(parse_workers) {
        return WorkerPlan {
            workers,
            reason: Reason::Explicit,
        };
    }
    if workload == Workload::Local {
        // No agent runs in this process, so the machine's size is irrelevant:
        // the floor is all this runtime needs, and reserving a core's worth of
        // threads for something that prints an answer and exits is the very
        // cost this module exists to avoid.
        return WorkerPlan {
            workers: MIN_WORKERS,
            reason: Reason::Local,
        };
    }
    let Some(cores) = cores.filter(|cores| *cores > 0) else {
        // No usable core count: the floor is all this runtime can be given.
        return WorkerPlan {
            workers: MIN_WORKERS,
            reason: Reason::UnknownCores,
        };
    };
    if workload == Workload::Server {
        // A server is not one of several peers: it serves all of them. Sharing
        // its cores with the terminals it serves would leave the machine short
        // exactly when the server has work to do.
        return WorkerPlan {
            workers: cores,
            reason: Reason::Server,
        };
    }
    match instances.filter(|instances| *instances > 0) {
        Some(instances) => {
            // Split the cores among the instances, rounding UP so the total
            // still covers the machine: with 24 cores and 8 instances each gets
            // 3, and 8 × 3 = 24 — the whole machine, no more.
            //
            // The floor is `MIN_WORKERS`, but never **above** the machine: one
            // core cannot be shared by two workers, and asking for two would
            // only add contention. So on a single-core machine the share is one
            // worker — less than the floor, because the floor is a preference
            // and the core count is a fact.
            let per_instance = cores.div_ceil(instances).max(MIN_WORKERS).min(cores);
            WorkerPlan {
                workers: per_instance,
                reason: Reason::SharedAmongInstances { instances, cores },
            }
        }
        // Could not tell how many instances are running. Keep today's behaviour
        // (one worker per core) rather than guessing: sharing on a wrong count
        // would slow a single instance down for no reason.
        None => WorkerPlan {
            workers: cores,
            reason: Reason::Unshared,
        },
    }
}

/// A positive worker count from an environment variable's text.
///
/// Surrounding whitespace is trimmed, so `"4 "` and `"4"` are the same count —
/// `ATOMCODE_WORKER_THREADS="$(cat file)"` carries a newline, and a person who
/// meant four should not silently get the computed value instead.
///
/// What is **not** a count: anything that is not a plain decimal number —
/// `"+4"`, `"4.5"`, `"0"`, `"-1"`, `"abc"`. A rejected value leaves the computed
/// count in place.
///
/// The count is also bounded by [`MAX_WORKERS`]. A value past it is refused
/// like any other unusable value: the computed count stays in place.
fn parse_workers(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: usize = trimmed.parse().ok()?;
    (value > 0 && value <= MAX_WORKERS).then_some(value)
}

/// The most worker threads this process will be given.
///
/// A fixed ceiling on the **explicit** count: more threads than this only adds
/// contention, and a value this large is a typo rather than an intent. It is
/// not the core count because that is what the *share* is computed from — a
/// person who asks for more threads than cores is asking for contention.
///
/// The computed share is not bounded by this: it is `cores / instances`, and
/// the cores are what they are. The ceiling is here for the number a person
/// typed.
const MAX_WORKERS: usize = 1024;

/// How many AtomCode instances are running on this machine, including this one.
///
/// Best effort by nature: the answer is a snapshot of a moment, and the
/// processes it counts may exit before it is used. That is fine — the count
/// only decides how many threads to reserve, and being off by one changes
/// nothing anyone would notice.
///
/// The count is of *this product's* processes, matched by executable name. A
/// different program that happens to be called `atomcode` would be counted;
/// that is acceptable because the consequence is a slightly different worker
/// count, not a wrong answer about anything.
///
/// **Servers are not peers.** `atomcode daemon` and `atomcode webui` are the
/// same binary as the terminal, so a name match counts them — but a server
/// keeps every core and does not divide them, so counting it would cut a
/// terminal's share for a process that never took one. They are left out.
///
/// The standalone `atomcode-daemon` binary is a separate program and never
/// reaches this code — it builds its own runtime. So each counts only its own
/// kind: a daemon does not divide the cores with the terminals, and vice
/// versa.
fn running_instances() -> Option<usize> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};
    // First pass: the **names** only. That is what every process has, and it
    // is what the match is on.
    let name = current_exe_name()?;
    let mut system = process_names(&name);
    // Second pass: the command lines, and only for the few processes whose
    // name is ours. Reading every command line on the machine is the expensive
    // part, and only our own processes can change the answer.
    let ours: Vec<sysinfo::Pid> = system
        .processes()
        .values()
        .filter(|process| {
            let process_name = process.name().to_string_lossy();
            strip_exe_suffix(&process_name).eq_ignore_ascii_case(&name)
        })
        .map(|process| process.pid())
        .collect();
    if ours.is_empty() {
        return None;
    }
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&ours),
        true,
        ProcessRefreshKind::new()
            .with_cmd(sysinfo::UpdateKind::Always)
            .without_cpu()
            .without_memory()
            .without_disk_usage(),
    );
    let count = system
        .processes()
        .values()
        .filter(|process| {
            let process_name = process.name().to_string_lossy();
            counts_as_instance(&process_name, &process_args(process), &name)
        })
        .count();
    (count > 0).then_some(count)
}

/// On macOS even a names-only sysinfo refresh allocates a Process and
/// requests the argument block for each PID. Reuse one path buffer to rule
/// out unrelated executables first. Leave inaccessible paths to sysinfo,
/// and fall back to the full scan on a failed or truncated enumeration.
#[cfg(target_os = "macos")]
fn candidate_pids(name: &str) -> Option<Vec<sysinfo::Pid>> {
    use std::os::unix::ffi::OsStrExt;

    // SAFETY: a null buffer with length zero requests the PID count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return None;
    }
    let mut pids = vec![0 as libc::pid_t; count as usize + 32];
    let bytes = std::mem::size_of_val(pids.as_slice()).try_into().ok()?;
    // SAFETY: bytes is the exact writable size of the live PID slice.
    let used = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if used <= 0 || used as usize >= pids.len() {
        return None;
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let mut candidates = Vec::new();
    for &pid in &pids[..used as usize] {
        // SAFETY: proc_pidpath receives a writable buffer of the stated size.
        let len = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        if len > 0 && (len as usize) < path.len() {
            let file = std::ffi::OsStr::from_bytes(&path[..len as usize]);
            if let Some(base) = std::path::Path::new(file).file_name() {
                if !strip_exe_suffix(&base.to_string_lossy()).eq_ignore_ascii_case(name) {
                    continue;
                }
            }
        }
        candidates.push(sysinfo::Pid::from_u32(pid as u32));
    }
    Some(candidates)
}

/// Processes that might have this executable name.
///
/// On Linux `sysinfo` keeps the `stat` file of every process *and thread* open
/// for a later refresh, and this runs off the main thread: growing the file
/// table of a process with more than one thread waits for an RCU grace period,
/// 16-36 ms for each doubling. Holding some 330 files made a 3 ms scan take 70,
/// on every launch.
///
/// The limit is `sysinfo`'s own global: every later `System` in this process
/// keeps no file open either. It changes no answer, only whether a *repeated*
/// refresh reopens a file, and every other use here is a scan made once.
fn process_names(_name: &str) -> sysinfo::System {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    // Says `false` where there is no such limit to set, which is fine.
    let _ = sysinfo::set_open_files_limit(0);
    let mut system = System::new();
    #[cfg(target_os = "macos")]
    let candidates = candidate_pids(_name);
    #[cfg(target_os = "macos")]
    let scope = candidates
        .as_deref()
        .map_or(ProcessesToUpdate::All, ProcessesToUpdate::Some);
    #[cfg(not(target_os = "macos"))]
    let scope = ProcessesToUpdate::All;
    system.refresh_processes_specifics(
        scope,
        true,
        ProcessRefreshKind::new()
            .without_cmd()
            .without_cpu()
            .without_memory()
            .without_disk_usage(),
    );
    system
}

/// Whether a process counts as one of this product's instances.
///
/// Its name has to be ours, and it must not be a **server**: a server keeps every
/// core and does not divide them, so counting it would cut a terminal's share
/// for a process that never took one.
///
/// Separate from the probing so the rule can be tested without a process table.
fn counts_as_instance(process_name: &str, args: &[String], our_name: &str) -> bool {
    strip_exe_suffix(process_name).eq_ignore_ascii_case(our_name) && !server_subcommand_in(args)
}

/// The arguments of a process, without the executable itself.
///
/// The executable is the program path, not an argument; the server subcommand
/// is the first argument after it.
fn process_args(process: &sysinfo::Process) -> Vec<String> {
    process
        .cmd()
        .iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// The name of this executable, without its directory or platform suffix.
///
/// Read at runtime rather than baked in at build time: this module lives in
/// the library, which is compiled into more than one binary, and
/// `CARGO_BIN_NAME` is only set for the binary target — in the library it is
/// absent, and a name of "None" would match nothing and silently disable the
/// sharing.
///
/// The daemon is a separate binary (`atomcode-daemon`) from the CLI
/// (`atomcode`), so each counts only its own kind — a daemon does not divide
/// the cores with the terminals, and vice versa.
fn current_exe_name() -> Option<String> {
    let path = std::env::current_exe().ok()?;
    let file = path.file_name()?.to_str()?;
    Some(strip_exe_suffix(file).to_ascii_lowercase())
}

/// The executable name without the platform's suffix.
///
/// Case-insensitive, like the comparison it feeds: the suffix on Windows is
/// written in either case, and `AtomCode.EXE` must lose it too.
///
/// No allocation: the name is compared case-insensitively anyway, so the
/// suffix is matched on the lowercase form without building one for every
/// process on the machine.
fn strip_exe_suffix(name: &str) -> &str {
    let trimmed = name.strip_suffix(".exe").unwrap_or(name);
    if trimmed.len() == name.len() {
        // Not an `.exe` name: check the upper case too, without allocating.
        if let Some(trimmed) = name.strip_suffix(".EXE") {
            return trimmed;
        }
    }
    trimmed
}

/// Whether `args` name a server subcommand.
///
/// The server check answers a different question from the one the parser
/// answers now: this reads the command line of **another** process, found by
/// name in the process table, where there is no `Cli` to ask. `plan()` does
/// not use it — the workload of this process comes from the parsed command
/// line, which is exact.
///
/// The subcommand is the **first** non-flag argument, not just any argument:
/// `atomcode resume daemon` resumes a session *named* "daemon" and is a
/// terminal, while `atomcode daemon` is the server. Matching anywhere would
/// mistake the first for the second.
///
/// A flag that takes its value as the **next** argument would otherwise make
/// that value look like the subcommand: `atomcode --resume daemon` resumes a
/// session named "daemon", and `atomcode -p webui` prompts with the text
/// "webui". The options that take a separate value are listed here.
fn server_subcommand_in(args: &[String]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let arg = arg.as_str();
        if arg == "--" {
            // Everything after `--` is positional — but the subcommand is the
            // first **argument**, and `--` itself is one. So there is nothing
            // here to match: the invocation named no subcommand.
            break;
        }
        if !arg.starts_with('-') {
            return SERVER_SUBCOMMANDS.contains(&arg);
        }
        // A flag whose value is the next argument: that value is not the
        // subcommand.
        if options_with_separate_value().contains(&arg) {
            args.next();
        }
    }
    false
}

/// The options whose value is the **next** argument rather than attached.
///
/// A value written as `--opt=value` keeps its value attached and needs no
/// help here — only the separated form can be mistaken for a subcommand.
///
/// Kept in step with the real parser by the CLI's
/// `the_worker_option_table_matches_the_parser`: an option added to the parser
/// and forgotten here would let its value be read as the subcommand —
/// `atomcode --resume daemon` would be taken for the server.
pub fn options_with_separate_value() -> &'static [&'static str] {
    &[
        "--follow-up",
        "--follow-up-new-file",
        "--system-prompt",
        "--system-prompt-file",
        "--append-system-prompt",
        "--append-system-prompt-file",
        "--resume",
        "--provider",
        "--model",
        "--lang",
        "--config",
        "--seed-config",
        "--dir",
        "-C",
        "--prompt",
        "-p",
        "--prompt-file",
        "--output-format",
        "--theme",
        "--festive",
        "--image",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plan for a plain terminal: not a server, cores to share.
    fn terminal(
        explicit: Option<&str>,
        cores: Option<usize>,
        instances: Option<usize>,
    ) -> WorkerPlan {
        plan_for(explicit, cores, instances, Workload::Agent)
    }

    /// The files are what made the scan slow, and they are countable where the
    /// time is not: see [`process_names`].
    #[cfg(target_os = "linux")]
    #[test]
    fn the_scan_keeps_no_file_open_per_process() {
        let open = || std::fs::read_dir("/proc/self/fd").unwrap().count();
        let before = open();
        let system = process_names("atomcode");
        // Half, not none: tests sharing this process open files of their own.
        let scanned = system.processes().len();
        assert!(scanned > 0);
        assert!(open().saturating_sub(before) <= scanned / 2);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_executable_prefilter_keeps_this_instance() {
        let name = current_exe_name().unwrap();
        let me = sysinfo::get_current_pid().unwrap();
        assert!(candidate_pids(&name).unwrap().contains(&me));
        assert!(process_names(&name).process(me).is_some());
    }

    #[test]
    fn one_instance_still_gets_every_core() {
        let plan = terminal(None, Some(24), Some(1));
        assert_eq!(plan.workers, 24);
        assert_eq!(
            plan.reason,
            Reason::SharedAmongInstances {
                instances: 1,
                cores: 24
            }
        );
    }

    #[test]
    fn eight_instances_share_the_cores() {
        // 24 cores, 8 instances → 3 each; 8 × 3 = 24, the whole machine.
        let plan = terminal(None, Some(24), Some(8));
        assert_eq!(plan.workers, 3);
        assert_eq!(
            plan.reason,
            Reason::SharedAmongInstances {
                instances: 8,
                cores: 24
            }
        );
    }

    #[test]
    fn the_share_rounds_up_so_the_machine_is_still_covered() {
        // 24 cores, 5 instances → ceil(24/5) = 5, and 5 × 5 = 25 ≥ 24.
        let plan = terminal(None, Some(24), Some(5));
        assert_eq!(plan.workers, 5);
    }

    #[test]
    fn a_share_never_drops_below_two() {
        // 24 cores, 100 instances → ceil(24/100) = 1, but one worker is
        // below the floor.
        let plan = terminal(None, Some(24), Some(100));
        assert_eq!(plan.workers, MIN_WORKERS);
    }

    #[test]
    fn a_share_never_exceeds_the_cores() {
        // Two cores, one instance: the share is 2, which is the whole machine.
        let plan = terminal(None, Some(2), Some(1));
        assert_eq!(plan.workers, 2);
        // One core, four instances: the floor would be 2, but there is only one
        // core to share — two workers on it would only add contention.
        let plan = terminal(None, Some(1), Some(4));
        assert_eq!(plan.workers, 1);
        // One core, one instance: that one instance gets it.
        let plan = terminal(None, Some(1), Some(1));
        assert_eq!(plan.workers, 1);
    }

    #[test]
    fn an_explicit_value_wins_over_the_share() {
        let plan = terminal(Some("6"), Some(24), Some(8));
        assert_eq!(plan.workers, 6);
        assert_eq!(plan.reason, Reason::Explicit);
    }

    #[test]
    fn an_explicit_value_wins_even_when_the_instance_count_is_unknown() {
        let plan = terminal(Some("6"), Some(24), None);
        assert_eq!(plan.workers, 6);
        assert_eq!(plan.reason, Reason::Explicit);
    }

    #[test]
    fn an_unparsable_explicit_value_falls_back_to_the_share() {
        for bad in ["", "  ", "abc", "0", "-1", "4.5", "+4", "4x", "1e3", "4 4"] {
            let plan = terminal(Some(bad), Some(24), Some(8));
            assert_eq!(
                plan.workers, 3,
                "{bad:?} should not have been accepted as a count"
            );
            assert_eq!(
                plan.reason,
                Reason::SharedAmongInstances {
                    instances: 8,
                    cores: 24
                },
                "{bad:?} should have fallen through to the computed count"
            );
        }
    }

    #[test]
    fn surrounding_whitespace_is_not_a_different_number() {
        // `ATOMCODE_WORKER_THREADS="$(echo 4)"` arrives with a newline, and a
        // shell that pads a value arrives with spaces. Those are the number
        // the person wrote, so they are accepted — what must be rejected is a
        // DIFFERENT number, not a differently-spelled one.
        for spaced in ["4", " 4", "4 ", "\t4\n", " 4 "] {
            let plan = terminal(Some(spaced), Some(24), Some(8));
            assert_eq!(plan.workers, 4, "{spaced:?} should read as 4");
            assert_eq!(plan.reason, Reason::Explicit);
        }
    }

    #[test]
    fn an_unknown_instance_count_keeps_todays_behaviour() {
        // A failed probe must not cost a working program its threads.
        let plan = terminal(None, Some(24), None);
        assert_eq!(plan.workers, 24);
        assert_eq!(plan.reason, Reason::Unshared);
    }

    #[test]
    fn an_unknown_core_count_falls_back_to_the_floor() {
        let plan = terminal(None, None, Some(8));
        assert_eq!(plan.workers, MIN_WORKERS);
        assert_eq!(
            plan.reason,
            Reason::UnknownCores,
            "the log must be able to tell this from the all-cores fallback"
        );
    }

    #[test]
    fn a_zero_core_count_is_not_a_core_count() {
        let plan = terminal(None, Some(0), Some(8));
        assert_eq!(plan.workers, MIN_WORKERS);
        assert_eq!(plan.reason, Reason::UnknownCores);
    }

    #[test]
    fn a_zero_instance_count_is_not_an_instance_count() {
        // No instance found means the probe failed, not that the machine is
        // empty — treating it as 1 would silently un-share the cores.
        let plan = terminal(None, Some(24), Some(0));
        assert_eq!(plan.workers, 24);
        assert_eq!(plan.reason, Reason::Unshared);
    }

    #[test]
    fn a_server_keeps_the_whole_machine() {
        // A server serves every client, so sharing its cores with the
        // terminals it serves would leave the machine short when it has work
        // to do.
        let plan = plan_for(None, Some(24), Some(8), Workload::Server);
        assert_eq!(plan.workers, 24);
        assert_eq!(plan.reason, Reason::Server);
    }

    #[test]
    fn an_explicit_value_still_wins_for_a_server() {
        let plan = plan_for(Some("6"), Some(24), Some(8), Workload::Server);
        assert_eq!(plan.workers, 6);
        assert_eq!(plan.reason, Reason::Explicit);
    }

    /// A command that runs no agent reserves the floor, not a share.
    ///
    /// It answers and exits, so a core's worth of threads would be reserved for
    /// work that never happens — and that reservation is exactly what this
    /// module exists to stop paying.
    #[test]
    fn a_local_command_takes_the_floor() {
        let plan = plan_for(None, Some(24), Some(8), Workload::Local);
        assert_eq!(plan.workers, MIN_WORKERS);
        assert_eq!(plan.reason, Reason::Local);
        // Its own reason, not `Unshared` (every core) and not `UnknownCores`
        // (which would mean the machine could not be measured).
        assert_ne!(plan.workers, 24);
    }

    /// An explicit count is still the answer a person asked for.
    #[test]
    fn an_explicit_value_still_wins_for_a_local_command() {
        let plan = plan_for(Some("6"), Some(24), Some(8), Workload::Local);
        assert_eq!(plan.workers, 6);
        assert_eq!(plan.reason, Reason::Explicit);
    }

    /// The probe runs only when its answer can change the count.
    ///
    /// Reading the process table enumerates every process on the machine, so it
    /// must not happen for an invocation that throws the answer away. An agent
    /// invocation does need it — unless someone already said how many threads
    /// they want, or the value they typed is not a count at all.
    #[test]
    fn only_an_agent_without_an_explicit_count_reads_the_process_table() {
        for workload in [Workload::Server, Workload::Local] {
            assert!(
                !needs_instance_probe(None, workload),
                "{workload:?} never looks at the instance count"
            );
            assert!(!needs_instance_probe(Some("6"), workload));
        }
        assert!(needs_instance_probe(None, Workload::Agent));
        assert!(!needs_instance_probe(Some("6"), Workload::Agent));
        // A value that is not a count is not an answer: the computed share is
        // still what the process gets.
        assert!(needs_instance_probe(Some("zero"), Workload::Agent));
        assert!(needs_instance_probe(Some("0"), Workload::Agent));
    }

    #[test]
    fn the_server_subcommand_is_recognised() {
        assert!(server_subcommand_in(&["daemon".into()]));
        assert!(server_subcommand_in(&["webui".into()]));
        // `acp` serves an editor for as long as it stays connected.
        assert!(server_subcommand_in(&["acp".into()]));
        // The subcommand's own options come **after** it.
        assert!(server_subcommand_in(&[
            "daemon".into(),
            "--port".into(),
            "13456".into()
        ]));
        // The one global option takes no value, so it never hides the subcommand.
        assert!(server_subcommand_in(&[
            "--no-telemetry".into(),
            "daemon".into()
        ]));
    }

    #[test]
    fn an_ordinary_invocation_is_not_a_server() {
        assert!(!server_subcommand_in(&[]));
        assert!(!server_subcommand_in(&["--continue".into()]));
        assert!(!server_subcommand_in(&["resume".into(), "abc".into()]));
        // A path that merely CONTAINS a server name is not the subcommand.
        assert!(!server_subcommand_in(&["daemon-notes.txt".into()]));
        // A session **named** like a server is not the server: the subcommand
        // comes first, and this one is `resume`.
        assert!(!server_subcommand_in(&["resume".into(), "daemon".into()]));
    }

    /// The value of an option that takes one is not the subcommand.
    ///
    /// `--resume daemon` resumes a session *named* "daemon", and `-p webui`
    /// prompts with the text "webui"; neither is the server. Without skipping
    /// the value, both would be taken for the subcommand — and a terminal would
    /// keep the whole machine instead of its share.
    #[test]
    fn an_options_value_is_not_the_subcommand() {
        for option in options_with_separate_value() {
            assert!(
                !server_subcommand_in(&[(*option).to_string(), "daemon".into()]),
                "{option} daemon must not read as the server subcommand"
            );
            assert!(
                !server_subcommand_in(&[(*option).to_string(), "webui".into()]),
                "{option} webui must not read as the server subcommand"
            );
        }
        // The same option written with an attached value is fine either way.
        assert!(server_subcommand_in(&[
            "--resume=abc".into(),
            "daemon".into()
        ]));
    }

    /// A value written attached to its option needs no help.
    #[test]
    fn an_attached_value_is_not_mistaken_for_the_subcommand() {
        assert!(server_subcommand_in(&[
            "--resume=abc".into(),
            "daemon".into()
        ]));
        assert!(!server_subcommand_in(&["--resume=abc".into()]));
    }

    /// A server is not a peer of the terminals: it keeps every core and does
    /// not divide them, so counting it would cut a terminal's share for a
    /// process that never took one.
    ///
    /// The command line is read without the executable itself, because that is
    /// the program path, not an argument.
    #[test]
    fn a_server_process_is_not_counted_as_an_instance() {
        // The rule itself, apart from any process table: a process counts when
        // its name is ours **and** it is not a server.
        let counts = |name: &str, args: &[&str]| {
            counts_as_instance(
                name,
                &args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>(),
                "atomcode",
            )
        };
        // A terminal is a peer: it counts.
        assert!(counts("atomcode", &["--continue"]));
        assert!(counts("atomcode", &[]));
        // A server is not: it keeps every core and never took a share.
        assert!(!counts("atomcode", &["daemon"]));
        assert!(!counts("atomcode", &["webui"]));
        assert!(!counts("atomcode", &["acp"]));
        assert!(!counts("atomcode", &["daemon", "--port", "13456"]));
        // Another program is not ours, whatever it is doing.
        assert!(!counts("somebody-else", &[]));
        // The name is matched without the platform's suffix, and case does not
        // matter.
        assert!(counts("AtomCode.exe", &[]));
    }
}
