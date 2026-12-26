//! Herdr is told which agent runs in its pane, what it is doing, and how to
//! bring the conversation back.
//!
//! Other terminals are told what this program is doing by an escape sequence
//! ([`crate::program_status`]). The terminal version of Herdr needs more: 0.9.5
//! does not read the sequence, the preview after it shows a program it does not
//! know as "agent", and the sequence cannot carry the command that resumes a
//! session after Herdr restarts. Its own `pane report-agent` does all three, and
//! replaces the sequence there: told both ways, the preview keeps "agent". (The
//! Herdr desktop app, as of 0.1.23, sets none of the variables this looks for
//! and reads the sequence.)
//!
//! **Never in the way.** A thread of its own runs the command, only the newest
//! report is worth sending, a command that hangs is given up on, and a failure
//! is only logged. Outside a Herdr pane nothing here exists.

use std::ffi::OsString;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::i18n::t;
use crate::program_status::{Need, ProgramStatus, APP};

/// How long one command may take. It normally takes milliseconds.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long leaving waits for the pane to be given back. Herdr notices by
/// itself soon after, so this is not worth a slow exit.
const GOODBYE: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub status: ProgramStatus,
    /// The session to resume, once it holds something to come back to.
    pub session: Option<String>,
}

enum Job {
    Report(Report),
    /// Give the pane back, and say when that is done.
    Release(Sender<()>),
}

pub(crate) struct Herdr {
    jobs: Sender<Job>,
}

impl Herdr {
    /// The Herdr pane this process runs in, if it is in one.
    pub fn from_env() -> Option<Self> {
        let pane = Pane::given(|name| std::env::var_os(name))?;
        let (jobs, queue) = mpsc::channel();
        std::thread::Builder::new()
            .name("herdr-report".into())
            .spawn(move || pane.serve(queue))
            .ok()?;
        Some(Self { jobs })
    }

    pub fn report(&self, report: Report) {
        let _ = self.jobs.send(Job::Report(report));
    }

    /// Take back what was reported. Waits, briefly, so that a report still on
    /// its way is not the last thing Herdr hears.
    pub fn release(&self) {
        let (done, finished) = mpsc::channel();
        if self.jobs.send(Job::Release(done)).is_ok() {
            let _ = finished.recv_timeout(GOODBYE);
        }
    }
}

struct Pane {
    herdr: OsString,
    id: String,
}

impl Pane {
    fn given(var: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        if var("HERDR_ENV")? != "1" {
            return None;
        }
        let filled = |name| var(name).filter(|value| !value.is_empty());
        Some(Self {
            herdr: filled("HERDR_BIN_PATH")?,
            id: filled("HERDR_PANE_ID")?.into_string().ok()?,
        })
    }

    fn serve(&self, queue: Receiver<Job>) {
        let mut seq = 0;
        // The session Herdr would resume. It keeps one until told of another,
        // or until the pane is released.
        let mut resumes: Option<String> = None;
        while let Ok(mut job) = queue.recv() {
            // Whatever is behind it is newer. A release is never skipped:
            // somebody waits for it.
            while matches!(job, Job::Report(_)) {
                match queue.try_recv() {
                    Ok(newer) => job = newer,
                    Err(_) => break,
                }
            }
            match job {
                Job::Report(report) => {
                    if resumes.is_some() && resumes != report.session {
                        self.run(&release_args(&self.id, next(&mut seq)));
                    }
                    self.run(&report_args(&self.id, next(&mut seq), &report));
                    resumes = report.session;
                }
                Job::Release(done) => {
                    self.run(&release_args(&self.id, next(&mut seq)));
                    resumes = None;
                    let _ = done.send(());
                }
            }
        }
    }

    fn run(&self, args: &[String]) {
        let mut command = Command::new(&self.herdr);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        atomcode_capabilities::process_utils::suppress_console_window_sync(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                tracing::debug!(%error, "herdr could not be run");
                return;
            }
        };
        let deadline = Instant::now() + PATIENCE;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        tracing::debug!(%status, verb = args[1], "herdr refused a report");
                    }
                    return;
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    tracing::debug!(verb = args[1], "herdr did not answer");
                    return;
                }
            }
        }
    }
}

/// Herdr drops a report whose number is not above the last one it took from the
/// same source, and an earlier run in this pane was the same source: so the
/// clock, and never the same number twice.
fn next(last: &mut u64) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    *last = now.max(*last + 1);
    *last
}

fn addressed(verb: &str, pane: &str, seq: u64) -> Vec<String> {
    let source = format!("custom:{APP}");
    let seq = seq.to_string();
    [
        "pane", verb, pane, "--source", &source, "--agent", APP, "--seq", &seq,
    ]
    .map(String::from)
    .to_vec()
}

fn release_args(pane: &str, seq: u64) -> Vec<String> {
    addressed("release-agent", pane, seq)
}

fn report_args(pane: &str, seq: u64, report: &Report) -> Vec<String> {
    let mut args = addressed("report-agent", pane, seq);
    // Herdr has no word for finished or failed: it marks a pane that came to
    // rest while nobody looked by itself.
    let (state, need) = match report.status {
        ProgramStatus::Idle | ProgramStatus::Done | ProgramStatus::Error => ("idle", None),
        ProgramStatus::Working => ("working", None),
        ProgramStatus::Blocked(need) => ("blocked", Some(need)),
    };
    args.extend(["--state".into(), state.into()]);
    if let Some(why) = need.map(Need::said) {
        args.extend(["--message".into(), t(why).into_owned()]);
    }
    if let Some(session) = &report.session {
        args.extend(["--agent-session-id".into(), session.clone()]);
        args.extend(["--", APP, "--resume", session].map(String::from));
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(status: ProgramStatus, session: Option<&str>) -> Report {
        Report {
            status,
            session: session.map(String::from),
        }
    }

    #[test]
    fn only_a_herdr_pane_is_reported_to() {
        let pane = |vars: &[(&str, &str)]| {
            Pane::given(|name| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.into())
            })
        };
        let whole = [
            ("HERDR_ENV", "1"),
            ("HERDR_BIN_PATH", "/bin/herdr"),
            ("HERDR_PANE_ID", "w1:p1"),
        ];
        assert_eq!(pane(&whole).unwrap().id, "w1:p1");
        for missing in 0..whole.len() {
            let mut vars = whole.to_vec();
            vars.remove(missing);
            assert!(pane(&vars).is_none(), "without {:?}", whole[missing]);
        }
        assert!(pane(&[("HERDR_ENV", "0"), whole[1], whole[2]]).is_none());
    }

    #[test]
    fn a_report_names_the_agent_and_how_to_come_back() {
        let args = report_args("w1:p1", 7, &report(ProgramStatus::Working, Some("abc")));
        assert_eq!(
            args.join(" "),
            "pane report-agent w1:p1 --source custom:atomcode --agent atomcode --seq 7 \
             --state working --agent-session-id abc -- atomcode --resume abc"
        );
        for status in [
            ProgramStatus::Idle,
            ProgramStatus::Done,
            ProgramStatus::Error,
        ] {
            let args = report_args("p", 1, &report(status, None)).join(" ");
            assert!(args.ends_with("--state idle"), "{args}");
        }
        let asked = ProgramStatus::Blocked(Need::Permission);
        let args = report_args("p", 1, &report(asked, None));
        assert_eq!(
            args[args.len() - 4..args.len() - 1],
            ["--state", "blocked", "--message"]
        );
    }

    #[test]
    fn numbers_only_go_up() {
        let mut seq = 0;
        let first = next(&mut seq);
        assert!(first > 1_700_000_000_000, "above an earlier run's");
        assert!(next(&mut seq) > first);
    }

    /// The whole way, with a stand-in for Herdr that writes down how it was
    /// called: another session is not resumed as the last one, and nothing
    /// follows the release.
    #[cfg(unix)]
    #[test]
    fn the_pane_is_told_and_given_back() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = (dir.path().join("herdr"), dir.path().join("log"));
        let script = format!("#!/bin/sh\necho \"$2 $*\" >> '{}'\n", log.display());
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pane = Pane {
            herdr: bin.into(),
            id: "w1:p1".into(),
        };
        let (jobs, queue) = mpsc::channel();
        let worker = std::thread::spawn(move || pane.serve(queue));
        let herdr = Herdr { jobs };
        let said = |lines: usize| {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let text = std::fs::read_to_string(&log).unwrap_or_default();
                if text.lines().count() >= lines || Instant::now() > deadline {
                    return text.lines().map(String::from).collect::<Vec<_>>();
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        herdr.report(report(ProgramStatus::Working, Some("one")));
        said(1);
        herdr.report(report(ProgramStatus::Idle, Some("two")));
        said(3);
        herdr.release();
        let said = said(4);
        drop(herdr);
        worker.join().unwrap();
        let verbs: Vec<_> = said
            .iter()
            .map(|line| line.split(' ').next().unwrap())
            .collect();
        assert_eq!(
            verbs,
            [
                "report-agent",
                "release-agent",
                "report-agent",
                "release-agent"
            ]
        );
        assert!(said[2].ends_with("--resume two"), "{said:?}");
    }
}
