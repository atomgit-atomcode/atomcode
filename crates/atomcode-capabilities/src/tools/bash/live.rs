//! The commands still running, as process groups, for a process that is ending.
//!
//! Every command runs in a session of its own, so nothing stops it when this
//! process goes away: `exit` runs no destructors, and neither does a signal. The
//! groups are kept in plain atomics, which an exit hook and a signal handler can
//! both read without a lock.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Once;

/// More than the 64 background jobs plus any likely number of foreground ones. A
/// command past it runs as usual and is only not stopped at exit.
const SLOTS: usize = 256;

static GROUPS: [AtomicI32; SLOTS] = [const { AtomicI32::new(0) }; SLOTS];
/// The process the groups belong to: a forked child that exits owns none of them.
static OWNER: AtomicI32 = AtomicI32::new(0);

/// A command's place in the list, given up before its process id can be reused.
pub(super) struct Running(usize);

impl Running {
    pub(super) fn new(pgid: i32) -> Option<Self> {
        static AT_EXIT: Once = Once::new();
        AT_EXIT.call_once(|| {
            // SAFETY: `getpid` cannot fail, and the hook only touches statics.
            unsafe {
                OWNER.store(libc::getpid(), Ordering::Release);
                libc::atexit(at_exit);
            }
        });
        GROUPS
            .iter()
            .position(|slot| {
                slot.compare_exchange(0, pgid, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            })
            .map(Self)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        GROUPS[self.0].store(0, Ordering::Release);
    }
}

extern "C" fn at_exit() {
    kill_running_commands();
}

/// Kill every command still running, with everything it started. Normal exits do
/// this by themselves; a signal handler that ends the process has to call it.
/// Async-signal-safe: atomics, `getpid` and `killpg` only.
pub fn kill_running_commands() {
    // SAFETY: plain system calls. A listed group's leader has not been reaped,
    // so its id still names that group.
    unsafe {
        if libc::getpid() != OWNER.load(Ordering::Acquire) {
            return;
        }
        for slot in &GROUPS {
            let pgid = slot.load(Ordering::Acquire);
            if pgid > 1 {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
}

/// Have each of `signals` stop the running commands before it ends this process,
/// for a front end with no handler of its own. A signal that is ignored (`nohup`)
/// or already handled is left as it is.
pub fn kill_commands_on(signals: &[i32]) {
    for &signal in signals {
        // SAFETY: zeroed `sigaction`s are valid, and the handler is signal-safe.
        unsafe {
            let mut current: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &mut current) != 0
                || current.sa_sigaction != libc::SIG_DFL
            {
                continue;
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// Kill the commands, then die of the signal that was sent.
extern "C" fn on_signal(signal: libc::c_int) {
    kill_running_commands();
    // SAFETY: both calls are async-signal-safe.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHILD: &str = "ATOMCODE_TEST_LIVE_COMMANDS";

    /// Run this test again in a process of its own, which leaves a background
    /// command running and then ends the way `how` says.
    fn process_that_ends(how: &str) -> i32 {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tools::bash::live::tests::no_command_outlives_this_process",
                "--nocapture",
            ])
            .env(CHILD, format!("{how}:{}", pid_file.display()))
            .output()
            .unwrap();
        let pid = std::fs::read_to_string(&pid_file).expect("the command started");
        pid.trim().parse().unwrap()
    }

    #[tokio::test]
    async fn no_command_outlives_this_process() {
        if let Ok(child) = std::env::var(CHILD) {
            let (how, pid_file) = child.split_once(':').unwrap();
            let world: std::sync::Arc<dyn crate::world::Shell> =
                std::sync::Arc::new(super::super::LocalShell);
            // A shell and what it started, so the whole group has to go.
            let command = format!(
                "sleep 300 & echo $! > '{pid_file}.new'; mv '{pid_file}.new' '{pid_file}'; wait"
            );
            let process = world.spawn(&command, &Default::default()).await.unwrap();
            while !std::path::Path::new(pid_file).exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            if how == "signal" {
                kill_commands_on(&[libc::SIGTERM]);
                unsafe { libc::raise(libc::SIGTERM) };
            }
            let _still_running = process;
            std::process::exit(0);
        }
        for how in ["exit", "signal"] {
            let pid = process_that_ends(how);
            let mut gone = false;
            for _ in 0..200 {
                // SAFETY: signal 0 only asks whether the process is there.
                if unsafe { libc::kill(pid, 0) } != 0 {
                    gone = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert!(gone, "{how}: the command is still running as {pid}");
        }
    }
}
