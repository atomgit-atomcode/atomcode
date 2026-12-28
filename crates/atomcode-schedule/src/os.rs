use atomcode_config::schedule::{Schedule, ScheduleTask};
#[cfg(any(test, not(target_os = "windows")))]
use std::path::PathBuf;
use std::sync::Arc;

/// The daemon manages jobs but is not the CLI executor. Fail explicitly when
/// its sibling executable is missing rather than installing an unusable job.
pub fn execution_binary() -> anyhow::Result<std::path::PathBuf> {
    // Android has no `atomcode` executable to start: the daemon is a library that
    // Kotlin loads into the app process, and the platform forbids executing
    // anything from the app's data directory. `current_exe()` there is the app
    // process itself, so returning it would spawn a second app instance that runs
    // `schedule run …` as its own (ignored) arguments — a job that looks started
    // and never does anything.
    if cfg!(target_os = "android") {
        anyhow::bail!(
            "a scheduled task runs the `atomcode` CLI as a separate process, and Android forbids \
             starting one from an app (the agent runs inside the app process instead)"
        );
    }
    let current = atomcode_config::util::installed_exe()?;
    if current.file_stem().and_then(|s| s.to_str()) == Some("atomcode-daemon") {
        let cli = current.with_file_name(if cfg!(windows) {
            "atomcode.exe"
        } else {
            "atomcode"
        });
        if !cli.is_file() {
            anyhow::bail!("AtomCode CLI executable is required beside the daemon");
        }
        return Ok(cli);
    }
    Ok(current)
}

/// What a background job is told of the person's environment. launchd and systemd start it
/// with a bare `PATH`, where its shell finds neither their tools nor `node`, and without
/// the product directory it would run with another configuration than it was made with.
/// No proxy variables: the job's definition is a file others may read.
pub const PASSED_ENV: &[&str] = &["PATH", "LANG", "LC_ALL"];

#[cfg(any(test, not(target_os = "windows")))]
fn environment() -> Vec<(String, String)> {
    PASSED_ENV
        .iter()
        .chain([&atomcode_config::distribution::HOME_ENV])
        .filter_map(|key| Some((key.to_string(), std::env::var(key).ok()?)))
        .filter(|(_, value)| !value.is_empty() && !value.contains('\n'))
        .collect()
}

/// The entries of a launchd `EnvironmentVariables` dictionary.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn launchd_environment(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(key, value)| {
            format!(
                "\t\t<key>{}</key>\n\t\t<string>{}</string>\n",
                xml_escape(key),
                xml_escape(value)
            )
        })
        .collect()
}

/// The `Environment=` lines of a systemd unit.
#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
pub(crate) fn systemd_environment(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(key, value)| {
            // `Environment=` takes no `$` expansion, only `%` specifiers.
            let assignment = format!("{key}={value}")
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%");
            format!("Environment=\"{assignment}\"\n")
        })
        .collect()
}

/// A plist without the environment it passes on: that is the terminal's it was written
/// from, and no part of what the task is.
#[cfg(all(unix, any(test, target_os = "macos")))]
fn without_environment(plist: &str) -> String {
    let Some((before, rest)) = plist.split_once("\t<key>EnvironmentVariables</key>\n") else {
        return plist.to_string();
    };
    match rest.split_once("\t</dict>\n") {
        Some((_, after)) => format!("{before}{after}"),
        None => plist.to_string(),
    }
}

// ---- InstallState ----

#[derive(Debug, PartialEq, Eq)]
pub enum InstallState {
    Installed,
    Missing,
    Unknown(String),
}

// ---- CommandRunner ----

pub trait CommandRunner {
    fn run(&self, program: &str, args: &[String]) -> std::io::Result<std::process::Output>;
}

pub struct RealCommandRunner;

impl RealCommandRunner {
    fn run_with_timeout(
        &self,
        program: &str,
        args: &[String],
        timeout: std::time::Duration,
    ) -> std::io::Result<std::process::Output> {
        use std::process::{Command, Stdio};
        use wait_timeout::ChildExt;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        match child.wait_timeout(timeout) {
            Ok(Some(_)) => child.wait_with_output(),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait_with_output();
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("{program} scheduler command timed out"),
                ))
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait_with_output();
                Err(error)
            }
        }
    }
}
impl CommandRunner for RealCommandRunner {
    fn run(&self, program: &str, args: &[String]) -> std::io::Result<std::process::Output> {
        self.run_with_timeout(program, args, std::time::Duration::from_secs(5))
    }
}

pub(crate) fn query_registration(
    runner: &dyn CommandRunner,
    program: &str,
    args: &[String],
) -> InstallState {
    match runner.run(program, args) {
        Ok(output) if output.status.success() => InstallState::Installed,
        Ok(output) => InstallState::Unknown(format!(
            "{program}: {}",
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(512)
                .collect::<String>()
        )),
        Err(error) => InstallState::Unknown(format!("{program}: {error}")),
    }
}

/// Run a command and bail if it exits non-zero.
pub(crate) fn run_checked(
    runner: &dyn CommandRunner,
    prog: &str,
    args: &[String],
) -> anyhow::Result<()> {
    let out = runner.run(prog, args)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("{prog} failed: {stderr}");
    }
    Ok(())
}

// ---- OsScheduler ----

pub trait OsScheduler {
    fn install(&self, task: &ScheduleTask) -> anyhow::Result<()>;
    fn install_at(&self, task: &ScheduleTask, _task_root: &std::path::Path) -> anyhow::Result<()> {
        self.install(task)
    }
    fn uninstall(&self, id: &str) -> anyhow::Result<()>;
    fn status(&self, id: &str) -> InstallState;
}

// ---- Launchd (macOS) ----

#[cfg(any(test, target_os = "macos"))]
pub struct Launchd {
    pub root: PathBuf,
    pub runner: Arc<dyn CommandRunner + Send + Sync>,
}

#[cfg(any(test, target_os = "macos"))]
impl Launchd {
    fn label(id: &str) -> String {
        format!("com.atomcode.schedule.{id}")
    }

    fn plist_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{}.plist", Self::label(id)))
    }

    /// Whether launchd is running this task now. Taking the job out would end the run.
    fn is_running(&self, id: &str) -> bool {
        let target = format!("gui/{}/{}", get_uid(), Self::label(id));
        self.runner
            .run("launchctl", &["print".into(), target])
            .is_ok_and(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout)
                        .lines()
                        .any(|line| line.trim() == "state = running")
            })
    }

    /// Renders a launchd plist for the given task.
    ///
    /// Note: launchd `StartCalendarInterval` calendar triggers are **not**
    /// retried after a missed fire (e.g. if the machine was asleep at the
    /// scheduled time).  Unlike systemd's `Persistent=true` or Windows Task
    /// Scheduler's default catch-up behaviour, launchd simply skips the missed
    /// invocation and waits for the next scheduled time.  This is a known
    /// launchd limitation.
    fn render_plist(id: &str, exe: &str, trigger: &LaunchdTrigger) -> String {
        let label = xml_escape(&Self::label(id));
        let exe = xml_escape(exe);
        let id_esc = xml_escape(id);
        let env = launchd_environment(&environment());
        let trigger_xml = match trigger {
            LaunchdTrigger::Calendar {
                hour,
                minute,
                weekday,
            } => {
                let mut dict = String::from("\t\t<dict>\n");
                if let Some(h) = hour {
                    dict.push_str(&format!(
                        "\t\t\t<key>Hour</key>\n\t\t\t<integer>{h}</integer>\n"
                    ));
                }
                if let Some(m) = minute {
                    dict.push_str(&format!(
                        "\t\t\t<key>Minute</key>\n\t\t\t<integer>{m}</integer>\n"
                    ));
                }
                if let Some(wd) = weekday {
                    dict.push_str(&format!(
                        "\t\t\t<key>Weekday</key>\n\t\t\t<integer>{wd}</integer>\n"
                    ));
                }
                dict.push_str("\t\t</dict>");
                format!("\t<key>StartCalendarInterval</key>\n{dict}")
            }
            LaunchdTrigger::Interval(secs) => {
                format!("\t<key>StartInterval</key>\n\t<integer>{secs}</integer>")
            }
        };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{exe}</string>
		<string>schedule</string>
		<string>run</string>
		<string>{id_esc}</string>
	</array>
	<key>EnvironmentVariables</key>
	<dict>
{env}	</dict>
{trigger_xml}
	<key>RunAtLoad</key>
	<false/>
</dict>
</plist>
"#
        )
    }
}

/// Load the job of `plist`, just after an older one of the same label was taken out.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn launchd_bootstrap(
    runner: &dyn CommandRunner,
    plist: &std::path::Path,
) -> anyhow::Result<()> {
    let bootstrap = [
        "bootstrap".to_string(),
        format!("gui/{}", get_uid()),
        plist.to_string_lossy().to_string(),
    ];
    // `bootout` returns before the old job is gone; bootstrapping the same
    // label meanwhile fails with an I/O error, so give it a moment.
    let mut attempt = 0;
    loop {
        match run_checked(runner, "launchctl", &bootstrap) {
            Err(_) if attempt < 5 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            result => return result,
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
impl OsScheduler for Launchd {
    fn install(&self, task: &ScheduleTask) -> anyhow::Result<()> {
        self.install_in(task, None)
    }
    fn install_at(&self, task: &ScheduleTask, root: &std::path::Path) -> anyhow::Result<()> {
        self.install_in(task, Some(root))
    }

    fn uninstall(&self, id: &str) -> anyhow::Result<()> {
        if !self.plist_path(id).exists() {
            return Ok(());
        }
        let uid = get_uid();
        let domain_target = format!("gui/{uid}/{}", Self::label(id));
        // Without its file a job in use is gone at the next login. Until then it finds
        // its task paused or deleted, and does nothing.
        let unloaded = if self.is_running(id) {
            Ok(())
        } else {
            run_checked(
                self.runner.as_ref(),
                "launchctl",
                &["bootout".to_string(), domain_target],
            )
        };
        let path = self.plist_path(id);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        unloaded
    }

    fn status(&self, id: &str) -> InstallState {
        if !self.plist_path(id).exists() {
            return InstallState::Missing;
        }
        query_registration(
            self.runner.as_ref(),
            "launchctl",
            &[
                "print".into(),
                format!("gui/{}/{}", get_uid(), Self::label(id)),
            ],
        )
    }
}

// ---- SystemdTimer (Linux) ----

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
pub struct SystemdTimer {
    pub root: PathBuf,
    pub runner: Arc<dyn CommandRunner + Send + Sync>,
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
impl SystemdTimer {
    fn service_name(id: &str) -> String {
        format!("atomcode-schedule-{id}.service")
    }

    fn timer_name(id: &str) -> String {
        format!("atomcode-schedule-{id}.timer")
    }

    fn service_path(&self, id: &str) -> PathBuf {
        self.root.join(Self::service_name(id))
    }

    fn timer_path(&self, id: &str) -> PathBuf {
        self.root.join(Self::timer_name(id))
    }

    fn render_service(id: &str, exe: &str) -> String {
        format!(
            "[Unit]\nDescription=Atomcode scheduled task: {id}\n\n\
             [Service]\nType=oneshot\n{env}ExecStart=\"{exe}\" schedule run {id}\n",
            env = systemd_environment(&environment()),
        )
    }

    fn render_timer(id: &str, cal: &OnCalendar) -> String {
        let on_cal = match cal {
            OnCalendar::Calendar(s) => format!("OnCalendar={s}"),
            // The first occurrence cannot depend on a service that has never run.
            OnCalendar::Interval(s) => format!("OnActiveSec={s}\nOnUnitActiveSec={s}"),
        };
        format!(
            "[Unit]\nDescription=Atomcode scheduler timer: {id}\n\n\
             [Timer]\n{on_cal}\nPersistent=true\n\n\
             [Install]\nWantedBy=timers.target\n"
        )
    }
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
impl OsScheduler for SystemdTimer {
    fn install(&self, task: &ScheduleTask) -> anyhow::Result<()> {
        self.install_in(task, None)
    }
    fn install_at(&self, task: &ScheduleTask, root: &std::path::Path) -> anyhow::Result<()> {
        self.install_in(task, Some(root))
    }

    fn uninstall(&self, id: &str) -> anyhow::Result<()> {
        if !self.timer_path(id).exists() && !self.service_path(id).exists() {
            return Ok(());
        }

        let disabled = run_checked(
            self.runner.as_ref(),
            "systemctl",
            &[
                "--user".to_string(),
                "disable".to_string(),
                "--now".to_string(),
                Self::timer_name(id),
            ],
        );
        for path in [self.timer_path(id), self.service_path(id)] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        let reloaded = run_checked(
            self.runner.as_ref(),
            "systemctl",
            &["--user".to_string(), "daemon-reload".to_string()],
        );
        disabled?;
        reloaded
    }

    fn status(&self, id: &str) -> InstallState {
        if !self.timer_path(id).exists() {
            return InstallState::Missing;
        }
        query_registration(
            self.runner.as_ref(),
            "systemctl",
            &["--user".into(), "is-enabled".into(), Self::timer_name(id)],
        )
    }
}

// ---- TaskSched (Windows) ----

#[cfg(any(test, target_os = "windows"))]
pub struct TaskSched {
    pub runner: Arc<dyn CommandRunner + Send + Sync>,
}

#[cfg(any(test, target_os = "windows"))]
impl TaskSched {
    fn task_name(id: &str) -> String {
        format!("atomcode\\schedule\\{id}")
    }
}

#[cfg(any(test, target_os = "windows"))]
impl OsScheduler for TaskSched {
    fn install(&self, task: &ScheduleTask) -> anyhow::Result<()> {
        self.install_in(task, None)
    }
    fn install_at(&self, task: &ScheduleTask, root: &std::path::Path) -> anyhow::Result<()> {
        self.install_in(task, Some(root))
    }

    fn uninstall(&self, id: &str) -> anyhow::Result<()> {
        let tn = Self::task_name(id);
        run_checked(
            self.runner.as_ref(),
            "schtasks",
            &[
                "/Delete".to_string(),
                "/F".to_string(),
                "/TN".to_string(),
                tn,
            ],
        )
    }

    fn status(&self, id: &str) -> InstallState {
        // schtasks doesn't use files in a local root; query via runner.
        // For a reliable cross-platform test path, we rely on the runner returning
        // success to indicate the task exists. In real usage, we'd parse output.
        let tn = Self::task_name(id);
        query_registration(
            self.runner.as_ref(),
            "schtasks",
            &["/Query".into(), "/TN".into(), tn],
        )
    }
}

// ---- Platform UID helper ----

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn get_uid() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: getuid() is always safe to call
        unsafe { libc::getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

// ---- current() — platform selector ----

#[cfg(target_os = "macos")]
pub fn current() -> anyhow::Result<Box<dyn OsScheduler + Send + Sync>> {
    let root = dirs::home_dir()
        .ok_or_else(|| anyhow::anyhow!("cannot determine home directory"))?
        .join("Library/LaunchAgents");
    Ok(Box::new(Launchd {
        root,
        runner: Arc::new(RealCommandRunner),
    }))
}

#[cfg(target_os = "linux")]
pub fn current() -> anyhow::Result<Box<dyn OsScheduler + Send + Sync>> {
    let root = dirs::home_dir()
        .ok_or_else(|| anyhow::anyhow!("cannot determine home directory"))?
        .join(".config/systemd/user");
    Ok(Box::new(SystemdTimer {
        root,
        runner: Arc::new(RealCommandRunner),
    }))
}

#[cfg(target_os = "windows")]
pub fn current() -> anyhow::Result<Box<dyn OsScheduler + Send + Sync>> {
    Ok(Box::new(TaskSched {
        runner: Arc::new(RealCommandRunner),
    }))
}

/// Android has no scheduler this product can install a job into.
///
/// It used to fall through to the systemd backend, so creating a task there
/// failed with `systemctl: No such file or directory` — which reads like a
/// broken phone rather than a platform where the feature is not available at
/// all. Saying so up front is the only honest answer: the daemon is a library
/// in the app process, and Android forbids starting a separate `atomcode`.
#[cfg(target_os = "android")]
pub fn current() -> anyhow::Result<Box<dyn OsScheduler + Send + Sync>> {
    Ok(Box::new(Unsupported::new(
        "Android has no system scheduler this app can register with, so there is no \
         registration to install. Tasks are run by the app itself while it is open: a \
         task stops when the app is killed, and there is no wakeup that starts it.",
    )))
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "windows",
    target_os = "android"
)))]
pub fn current() -> anyhow::Result<Box<dyn OsScheduler + Send + Sync>> {
    // Other platforms keep the best-effort systemd backend: it is the closest
    // thing to a portable scheduler, and the failure is reported, not hidden.
    let root = dirs::home_dir()
        .ok_or_else(|| anyhow::anyhow!("cannot determine home directory"))?
        .join(".config/systemd/user");
    Ok(Box::new(SystemdTimer {
        root,
        runner: Arc::new(RealCommandRunner),
    }))
}

/// A platform with no scheduler this product can register a job into.
///
/// Every method states that, instead of pretending to install something. The
/// definition is still saved (the store is the authority on what was asked for);
/// only the OS registration is refused.
#[cfg(any(test, target_os = "android"))]
pub struct Unsupported {
    reason: &'static str,
}

#[cfg(any(test, target_os = "android"))]
impl Unsupported {
    pub fn new(reason: &'static str) -> Self {
        Self { reason }
    }
}

#[cfg(any(test, target_os = "android"))]
impl OsScheduler for Unsupported {
    fn install(&self, task: &ScheduleTask) -> anyhow::Result<()> {
        // The in-process runner this platform falls back to only fires
        // interval/daily/weekly/hourly tasks — `timing::previous` has no cron
        // answer. Saying "the app runs tasks itself" for a cron task would be a
        // lie: it never fires one, and the definition just sits there.
        if matches!(task.schedule, Schedule::Cron { .. }) {
            anyhow::bail!(
                "cron tasks are not run by the in-process scheduler yet (only interval, daily, \
                 weekly and hourly); the definition is saved, but nothing will fire it on this \
                 platform"
            );
        }
        anyhow::bail!("{}", self.reason)
    }

    /// Nothing was ever registered, so there is nothing to remove. Returning an
    /// error here would make deleting a task look like it failed.
    fn uninstall(&self, _id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// `Unknown`, not `Missing`: the task is not "not registered yet", the
    /// platform cannot register it at all. The panel shows this text.
    fn status(&self, _id: &str) -> InstallState {
        InstallState::Unknown(self.reason.to_string())
    }
}

// ---- Shared helpers ----

/// Escape a string for safe inclusion inside a plist `<string>` element.
///
/// Replaces `&`, `<`, `>`, and `"` with their XML entity equivalents so that
/// paths containing those characters produce well-formed plist XML.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

fn hhmm(s: &str) -> anyhow::Result<(u8, u8)> {
    let (h, m) = s
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("bad time {s}"))?;
    Ok((h.parse()?, m.parse()?))
}

// ---- systemd ----

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
#[derive(Debug, PartialEq, Eq)]
pub enum OnCalendar {
    Calendar(String),
    Interval(String),
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
pub fn systemd_calendar(s: &Schedule) -> anyhow::Result<OnCalendar> {
    Ok(match s {
        Schedule::Daily { time } => {
            let (h, m) = hhmm(time)?;
            OnCalendar::Calendar(format!("*-*-* {h:02}:{m:02}:00"))
        }
        Schedule::Weekly { weekday, time } => {
            let (h, m) = hhmm(time)?;
            OnCalendar::Calendar(format!("{} *-*-* {h:02}:{m:02}:00", dow_abbr(*weekday)?))
        }
        Schedule::Hourly => OnCalendar::Calendar("hourly".into()),
        Schedule::Interval { every_minutes } => OnCalendar::Interval(format!("{every_minutes}min")),
        Schedule::Manual => anyhow::bail!("manual tasks cannot be registered with an OS scheduler"),
        Schedule::Cron { .. } => {
            anyhow::bail!(
                "cron schedules are not supported on systemd timers; use a simple frequency"
            )
        }
    })
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
fn dow_abbr(wd: u8) -> anyhow::Result<&'static str> {
    if wd == 0 || wd > 7 {
        anyhow::bail!("bad weekday {wd}");
    }
    Ok(["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][(wd - 1) as usize])
}

// ---- launchd ----

#[cfg(any(test, target_os = "macos"))]
#[derive(Debug, PartialEq, Eq)]
pub enum LaunchdTrigger {
    Calendar {
        hour: Option<u8>,
        minute: Option<u8>,
        weekday: Option<u8>,
    },
    Interval(u64),
}

#[cfg(any(test, target_os = "macos"))]
pub fn launchd_calendar(s: &Schedule) -> anyhow::Result<LaunchdTrigger> {
    Ok(match s {
        Schedule::Daily { time } => {
            let (h, m) = hhmm(time)?;
            LaunchdTrigger::Calendar {
                hour: Some(h),
                minute: Some(m),
                weekday: None,
            }
        }
        Schedule::Weekly { weekday, time } => {
            if *weekday == 0 || *weekday > 7 {
                anyhow::bail!("bad weekday {weekday}");
            }
            let (h, m) = hhmm(time)?;
            LaunchdTrigger::Calendar {
                hour: Some(h),
                minute: Some(m),
                weekday: Some(*weekday % 7), // launchd Sunday=0; 7 % 7 == 0
            }
        }
        Schedule::Hourly => LaunchdTrigger::Calendar {
            hour: None,
            minute: Some(0),
            weekday: None,
        },
        Schedule::Interval { every_minutes } => {
            LaunchdTrigger::Interval(*every_minutes as u64 * 60)
        }
        Schedule::Manual => anyhow::bail!("manual tasks cannot be registered with an OS scheduler"),
        Schedule::Cron { .. } => {
            anyhow::bail!(
                "cron schedules are not supported on macOS launchd; use a simple frequency"
            )
        }
    })
}

// ---- schtasks ----

#[cfg(any(test, target_os = "windows"))]
pub fn schtasks_args(s: &Schedule) -> anyhow::Result<Vec<String>> {
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    Ok(match s {
        Schedule::Daily { time } => {
            let (h, m) = hhmm(time)?;
            v(&["/SC", "DAILY", "/ST"])
                .into_iter()
                .chain([format!("{h:02}:{m:02}")])
                .collect()
        }
        Schedule::Weekly { weekday, time } => {
            let (h, m) = hhmm(time)?;
            v(&["/SC", "WEEKLY", "/D"])
                .into_iter()
                .chain([
                    schtasks_dow(*weekday)?.into(),
                    "/ST".into(),
                    format!("{h:02}:{m:02}"),
                ])
                .collect()
        }
        // On the hour. Without a start it counts from the minute it was registered.
        Schedule::Hourly => v(&["/SC", "HOURLY", "/ST", "00:00"]),
        Schedule::Interval { every_minutes } => v(&["/SC", "MINUTE", "/MO"])
            .into_iter()
            .chain([every_minutes.to_string()])
            .collect(),
        Schedule::Manual => anyhow::bail!("manual tasks cannot be registered with an OS scheduler"),
        Schedule::Cron { .. } => {
            anyhow::bail!(
                "cron schedules are not supported on Windows Task Scheduler; use a simple frequency"
            )
        }
    })
}

#[cfg(any(test, target_os = "windows"))]
fn schtasks_dow(wd: u8) -> anyhow::Result<&'static str> {
    if wd == 0 || wd > 7 {
        anyhow::bail!("bad weekday {wd}");
    }
    Ok(["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"][(wd - 1) as usize])
}

// ---- Tests ----

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_config::schedule::Schedule;

    /// A platform with no scheduler must refuse to register — and say why — rather
    /// than fall through to systemd and report `systemctl: No such file or
    /// directory`, which reads like a broken machine. Android is that platform.
    #[test]
    fn a_platform_without_a_scheduler_refuses_and_explains() {
        let scheduler = Unsupported::new("no scheduler on this platform");
        let task = sample_task("unsupported");

        let error = scheduler.install(&task).unwrap_err();
        assert!(
            format!("{error:#}").contains("no scheduler on this platform"),
            "the refusal must carry the reason: {error:#}"
        );
        assert_eq!(
            scheduler.status("unsupported"),
            InstallState::Unknown("no scheduler on this platform".into())
        );
        // Nothing was registered, so removing it is not a failure.
        assert!(scheduler.uninstall("unsupported").is_ok());
    }

    /// A cron task on a platform with no OS scheduler is refused with the honest
    /// reason: the in-process runner has no cron answer either (`timing::previous`
    /// returns None for it), so the generic "the app runs tasks itself" would be
    /// a lie — it never fires one.
    #[test]
    fn a_cron_task_on_an_unsupported_platform_says_it_will_never_fire() {
        let scheduler = Unsupported::new("no scheduler on this platform");
        let mut task = sample_task("cron-unsupported");
        task.schedule = Schedule::Cron {
            expr: "* * * * *".into(),
        };

        let error = scheduler.install(&task).unwrap_err();
        assert!(
            format!("{error:#}").contains("not run by the in-process scheduler"),
            "the cron refusal must name the real limit: {error:#}"
        );
    }

    /// The job is started by running the `atomcode` CLI as a child process. On a
    /// platform where that executable does not exist (Android), saying so beats
    /// spawning whatever `current_exe()` happens to be and calling it started.
    #[test]
    fn an_environment_without_the_cli_reports_why_a_job_cannot_start() {
        if !cfg!(target_os = "android") {
            // The guard is Android-only; on a desktop the CLI resolution is real
            // and covered by the daemon's own tests.
            return;
        }
        let error = execution_binary().unwrap_err();
        assert!(format!("{error:#}").contains("Android"));
    }

    #[test]
    fn systemd_oncalendar_translation() {
        assert_eq!(
            systemd_calendar(&Schedule::Daily {
                time: "09:30".into()
            })
            .unwrap(),
            OnCalendar::Calendar("*-*-* 09:30:00".into())
        );
        assert_eq!(
            systemd_calendar(&Schedule::Hourly).unwrap(),
            OnCalendar::Calendar("hourly".into())
        );
        assert_eq!(
            systemd_calendar(&Schedule::Interval { every_minutes: 30 }).unwrap(),
            OnCalendar::Interval("30min".into())
        );
        assert_eq!(
            systemd_calendar(&Schedule::Weekly {
                weekday: 1,
                time: "16:00".into()
            })
            .unwrap(),
            OnCalendar::Calendar("Mon *-*-* 16:00:00".into())
        );
    }

    #[test]
    fn launchd_calendar_translation() {
        // Daily 09:30 → {Hour:9, Minute:30}
        let d = launchd_calendar(&Schedule::Daily {
            time: "09:30".into(),
        })
        .unwrap();
        assert_eq!(
            d,
            LaunchdTrigger::Calendar {
                hour: Some(9),
                minute: Some(30),
                weekday: None
            }
        );
        // Interval 30min → StartInterval 1800
        assert_eq!(
            launchd_calendar(&Schedule::Interval { every_minutes: 30 }).unwrap(),
            LaunchdTrigger::Interval(1800)
        );
    }

    #[test]
    fn schtasks_args_translation() {
        let a = schtasks_args(&Schedule::Daily {
            time: "09:30".into(),
        })
        .unwrap();
        assert!(
            a.contains(&"/SC".to_string())
                && a.contains(&"DAILY".to_string())
                && a.windows(2).any(|w| w[0] == "/ST" && w[1] == "09:30")
        );
    }

    #[test]
    fn cron_kind_rejected_on_launchd() {
        assert!(launchd_calendar(&Schedule::Cron {
            expr: "0 9 * * *".into()
        })
        .is_err());
    }

    #[test]
    fn cron_kind_rejected_on_schtasks() {
        assert!(schtasks_args(&Schedule::Cron {
            expr: "0 9 * * *".into()
        })
        .is_err());
    }

    #[test]
    fn cron_kind_rejected_on_systemd() {
        assert!(systemd_calendar(&Schedule::Cron {
            expr: "0 9 * * *".into()
        })
        .is_err());
    }

    #[test]
    fn launchd_weekly_sunday_conversion() {
        // weekday=7 (Sun in 1-7 convention) must map to launchd weekday=0 (Sun)
        assert_eq!(
            launchd_calendar(&Schedule::Weekly {
                weekday: 7,
                time: "08:00".into()
            })
            .unwrap(),
            LaunchdTrigger::Calendar {
                hour: Some(8),
                minute: Some(0),
                weekday: Some(0)
            }
        );
    }

    #[test]
    fn invalid_weekday_zero_rejected() {
        assert!(dow_abbr(0).is_err());
        assert!(launchd_calendar(&Schedule::Weekly {
            weekday: 0,
            time: "08:00".into()
        })
        .is_err());
        assert!(schtasks_args(&Schedule::Weekly {
            weekday: 0,
            time: "08:00".into()
        })
        .is_err());
    }

    // ---- FakeRunner for OsScheduler end-to-end tests ----

    struct FakeRunner {
        calls: std::sync::Mutex<Vec<(String, Vec<String>)>>,
        /// If Some((prog_substr, arg_substr)), return non-zero exit for calls where
        /// the program contains prog_substr AND any arg contains arg_substr.
        fail_if: Option<(String, String)>,
    }

    impl FakeRunner {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Default::default(),
                fail_if: None,
            })
        }

        /// Return a FakeRunner that fails when program matches prog_substr AND
        /// any argument contains arg_substr.
        fn failing(prog_substr: &str, arg_substr: &str) -> Arc<Self> {
            Arc::new(Self {
                calls: Default::default(),
                fail_if: Some((prog_substr.into(), arg_substr.into())),
            })
        }

        fn calls(&self) -> Vec<(String, Vec<String>)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, p: &str, a: &[String]) -> std::io::Result<std::process::Output> {
            self.calls.lock().unwrap().push((p.into(), a.to_vec()));
            if let Some((prog_sub, arg_sub)) = &self.fail_if {
                if p.contains(prog_sub.as_str()) && a.iter().any(|x| x.contains(arg_sub.as_str())) {
                    return Ok(std::process::Output {
                        status: {
                            #[cfg(unix)]
                            {
                                std::os::unix::process::ExitStatusExt::from_raw(1)
                            }
                            // `Default::default()` here was exit code 0 — the fake
                            // "failure" read as success on Windows, so a runner that was
                            // meant to refuse reported that it worked.
                            #[cfg(windows)]
                            {
                                std::os::windows::process::ExitStatusExt::from_raw(1)
                            }
                            #[cfg(not(any(unix, windows)))]
                            {
                                Default::default()
                            }
                        },
                        stdout: vec![],
                        stderr: b"simulated failure".to_vec(),
                    });
                }
            }
            Ok(std::process::Output {
                status: Default::default(),
                stdout: vec![],
                stderr: vec![],
            })
        }
    }

    fn sample_task(id: &str) -> ScheduleTask {
        atomcode_config::schedule::ScheduleTask {
            id: id.into(),
            title: "Test task".into(),
            prompt: "do something".into(),
            cwd: "/tmp".into(),
            schedule: Schedule::Daily {
                time: "09:30".into(),
            },
            permission_mode: "plan".into(),
            allow_unattended_auto: false,
            notify: "important".into(),
            enabled: true,
            created_at: 0,
            last_run_at: None,
            last_status: None,
            follow_up: None,
        }
    }

    // ---- SystemdTimer fake-runner tests ----

    #[test]
    fn systemd_install_writes_units_and_enables() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new();
        let sched = SystemdTimer {
            root: tmp.path().to_path_buf(),
            runner: runner.clone(),
        };
        let task = sample_task("t1");

        sched.install(&task).unwrap();

        // .service and .timer written
        assert!(tmp.path().join("atomcode-schedule-t1.service").exists());
        let timer_content =
            std::fs::read_to_string(tmp.path().join("atomcode-schedule-t1.timer")).unwrap();
        assert!(
            timer_content.contains("OnCalendar=*-*-* 09:30:00"),
            "missing OnCalendar: {timer_content}"
        );
        assert!(
            timer_content.contains("Persistent=true"),
            "missing Persistent=true: {timer_content}"
        );

        // runner called systemctl --user enable --now
        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|(p, a)| p == "systemctl" && a.iter().any(|x| x == "enable")),
            "no systemctl enable call found: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|(p, a)| p == "systemctl" && a.iter().any(|x| x == "--now")),
            "no --now flag in systemctl call: {calls:?}"
        );

        // status reflects installed
        assert_eq!(sched.status("t1"), InstallState::Installed);

        // uninstall removes files
        sched.uninstall("t1").unwrap();
        assert!(!tmp.path().join("atomcode-schedule-t1.timer").exists());
        assert!(!tmp.path().join("atomcode-schedule-t1.service").exists());
        assert_eq!(sched.status("t1"), InstallState::Missing);

        // uninstall is idempotent
        sched.uninstall("t1").unwrap();
    }

    #[test]
    fn systemd_interval_uses_on_unit_active_sec() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new();
        let sched = SystemdTimer {
            root: tmp.path().to_path_buf(),
            runner: runner.clone(),
        };
        let mut task = sample_task("t2");
        task.schedule = Schedule::Interval { every_minutes: 15 };

        sched.install(&task).unwrap();

        let timer_content =
            std::fs::read_to_string(tmp.path().join("atomcode-schedule-t2.timer")).unwrap();
        assert!(
            timer_content.contains("OnUnitActiveSec=15min"),
            "expected OnUnitActiveSec=15min, got: {timer_content}"
        );
        assert!(timer_content.contains("Persistent=true"));
        assert!(
            timer_content.contains("OnActiveSec=15min"),
            "first occurrence must have its own trigger"
        );
        task.schedule = Schedule::Interval { every_minutes: 20 };
        sched.install(&task).unwrap();
        let calls = runner.calls();
        assert!(calls.iter().any(|(program, args)| program == "systemctl"
            && args == &["--user", "stop", "atomcode-schedule-t2.timer"]));
        assert!(
            !calls.iter().any(|(_, args)| args
                .iter()
                .any(|arg| arg == "atomcode-schedule-t2.service")
                && args.iter().any(|arg| arg == "stop")),
            "changing a timer must leave an active job alone"
        );
    }

    #[test]
    fn systemd_service_contains_quoted_exec_start() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new();
        let sched = SystemdTimer {
            root: tmp.path().to_path_buf(),
            runner: runner.clone(),
        };
        let task = sample_task("t3");

        sched.install(&task).unwrap();

        let svc_content =
            std::fs::read_to_string(tmp.path().join("atomcode-schedule-t3.service")).unwrap();
        // ExecStart must quote the exe path
        assert!(
            svc_content.contains("ExecStart=\""),
            "ExecStart must open with quote: {svc_content}"
        );
        assert!(
            svc_content.contains("schedule run t3"),
            "no 'schedule run t3' in service: {svc_content}"
        );
        assert!(
            svc_content.contains("Type=oneshot"),
            "no Type=oneshot in service: {svc_content}"
        );
    }

    /// #3: install must propagate non-zero exit from systemctl enable as an error.
    ///
    /// systemd is the Linux half of this file; on a host without it the install refuses
    /// before the runner is consulted, so the claim only holds where the impl does.
    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn systemd_install_fails_when_enable_returns_nonzero() {
        let tmp = tempfile::tempdir().unwrap();
        // Fail when systemctl is called with "enable" as an argument
        let runner = FakeRunner::failing("systemctl", "enable");
        let sched = SystemdTimer {
            root: tmp.path().to_path_buf(),
            runner,
        };
        let task = sample_task("t_fail");

        let result = sched.install(&task);
        assert!(
            result.is_err(),
            "install should fail when systemctl enable returns non-zero"
        );
        let msg = format!("{}", result.unwrap_err());
        assert!(
            msg.contains("systemctl"),
            "error should mention systemctl: {msg}"
        );
    }

    // ---- Launchd fake-runner tests ----

    #[test]
    #[cfg(target_os = "macos")]
    fn launchd_install_writes_plist_and_bootstraps() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new();
        let sched = Launchd {
            root: tmp.path().to_path_buf(),
            runner: runner.clone(),
        };
        let task = sample_task("lt1");

        sched.install(&task).unwrap();

        // plist file written with the right label
        let plist_path = tmp.path().join("com.atomcode.schedule.lt1.plist");
        assert!(
            plist_path.exists(),
            "plist not written at {}",
            plist_path.display()
        );
        let plist_content = std::fs::read_to_string(&plist_path).unwrap();
        assert!(
            plist_content.contains("com.atomcode.schedule.lt1"),
            "label missing"
        );
        assert!(
            plist_content.contains("schedule"),
            "ProgramArguments missing schedule"
        );
        assert!(
            plist_content.contains("StartCalendarInterval"),
            "trigger missing"
        );
        // #7: plist key/integer must be on separate lines
        assert!(
            !plist_content.contains("<key>Hour</key><integer>"),
            "Hour key and integer must be on separate lines: {plist_content}"
        );

        // launchctl bootstrap called with gui/<uid> domain (#4)
        let calls = runner.calls();
        let bootstrap_call = calls
            .iter()
            .find(|(p, a)| p == "launchctl" && a.iter().any(|x| x == "bootstrap"));
        assert!(
            bootstrap_call.is_some(),
            "no launchctl bootstrap call: {calls:?}"
        );
        let (_, boot_args) = bootstrap_call.unwrap();
        assert!(
            boot_args.iter().any(|x| x.starts_with("gui/")),
            "bootstrap domain must be gui/<uid>: {boot_args:?}"
        );
        // plist path must appear in the bootstrap args (#4)
        assert!(
            boot_args.iter().any(|x| x.ends_with(".plist")),
            "bootstrap args must include plist path: {boot_args:?}"
        );

        assert_eq!(sched.status("lt1"), InstallState::Installed);

        sched.uninstall("lt1").unwrap();
        assert!(!plist_path.exists());
        assert_eq!(sched.status("lt1"), InstallState::Missing);

        // idempotent second uninstall
        sched.uninstall("lt1").unwrap();
    }

    /// A: install twice on same task must be Ok (idempotent via bootout before bootstrap).
    #[test]
    #[cfg(target_os = "macos")]
    fn launchd_install_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new();
        let sched = Launchd {
            root: tmp.path().to_path_buf(),
            runner: runner.clone(),
        };
        let task = sample_task("lt_idem");

        // First install — must succeed.
        sched.install(&task).unwrap();
        // Second install — must also succeed (bootout before bootstrap makes it idempotent).
        sched.install(&task).unwrap();

        // Both installs must have issued a bootout call (best-effort pre-cleanup).
        let calls = runner.calls();
        let bootout_calls: Vec<_> = calls
            .iter()
            .filter(|(p, a)| p == "launchctl" && a.iter().any(|x| x == "bootout"))
            .collect();
        assert!(
            bootout_calls.len() >= 2,
            "expected ≥2 bootout calls (one per install): {calls:?}"
        );

        // Status still shows installed after second install.
        assert_eq!(sched.status("lt_idem"), InstallState::Installed);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn launchd_interval_uses_start_interval() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = FakeRunner::new();
        let sched = Launchd {
            root: tmp.path().to_path_buf(),
            runner: runner.clone(),
        };
        let mut task = sample_task("lt2");
        task.schedule = Schedule::Interval { every_minutes: 10 };

        sched.install(&task).unwrap();

        let plist_content =
            std::fs::read_to_string(tmp.path().join("com.atomcode.schedule.lt2.plist")).unwrap();
        // 10 minutes = 600 seconds
        assert!(
            plist_content.contains("StartInterval"),
            "no StartInterval: {plist_content}"
        );
        assert!(
            plist_content.contains("600"),
            "wrong interval seconds: {plist_content}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn launchd_leaves_a_run_in_progress_alone() {
        #[derive(Default)]
        struct Busy(std::sync::Mutex<Vec<String>>);
        impl CommandRunner for Busy {
            fn run(&self, _: &str, args: &[String]) -> std::io::Result<std::process::Output> {
                self.0.lock().unwrap().push(args[0].clone());
                Ok(std::process::Output {
                    status: std::os::unix::process::ExitStatusExt::from_raw(0),
                    stdout: b"gui/501/x = {\n\tactive count = 1\n\tstate = running\n}\n".to_vec(),
                    stderr: Vec::new(),
                })
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut task = sample_task("busy");
        let quiet = Launchd {
            root: tmp.path().to_path_buf(),
            runner: FakeRunner::new(),
        };
        quiet.install(&task).unwrap();
        let runner = Arc::new(Busy::default());
        let busy = Launchd {
            root: tmp.path().to_path_buf(),
            runner: runner.clone(),
        };
        // Registered as it is: nothing to do. Under another rule: later, and said so.
        busy.install(&task).unwrap();
        task.schedule = Schedule::Interval { every_minutes: 10 };
        let refused = busy.install(&task).unwrap_err().to_string();
        assert!(refused.contains("is running"), "{refused}");
        let plist = busy.plist_path("busy");
        assert!(!std::fs::read_to_string(&plist)
            .unwrap()
            .contains("StartInterval"));
        // Paused or deleted, it is not started again after the next login.
        busy.uninstall("busy").unwrap();
        assert!(!plist.exists());
        assert!(!runner.0.lock().unwrap().iter().any(|a| a == "bootout"));
    }

    // ---- TaskSched fake-runner tests ----

    #[test]
    fn tasksched_install_calls_schtasks_create() {
        let runner = FakeRunner::new();
        let sched = TaskSched {
            runner: runner.clone(),
        };
        let task = sample_task("ws1");

        sched.install(&task).unwrap();

        let calls = runner.calls();
        let create_call = calls
            .iter()
            .find(|(p, a)| p == "schtasks" && a.iter().any(|x| x == "/Create"));
        assert!(create_call.is_some(), "no schtasks /Create call: {calls:?}");

        let (_, args) = create_call.unwrap();
        assert!(
            args.iter().any(|x| x.contains("ws1")),
            "task id missing: {args:?}"
        );
        assert!(
            args.iter().any(|x| x == "DAILY"),
            "DAILY flag missing: {args:?}"
        );
        // A laptop on battery runs it too.
        let (program, args) = calls.last().unwrap();
        assert_eq!(program, "powershell");
        assert!(
            args[3].contains("-TaskName 'ws1'") && args[3].contains("-AllowStartIfOnBatteries"),
            "{args:?}"
        );
    }

    #[test]
    fn tasksched_uninstall_calls_delete_with_task_name() {
        let runner = FakeRunner::new();
        let sched = TaskSched {
            runner: runner.clone(),
        };

        sched.uninstall("ws1").unwrap();

        let calls = runner.calls();
        let delete_call = calls
            .iter()
            .find(|(p, a)| p == "schtasks" && a.iter().any(|x| x == "/Delete"));
        assert!(delete_call.is_some(), "no schtasks /Delete call: {calls:?}");
        let (_, del_args) = delete_call.unwrap();
        // #5: assert /TN is present and task name contains the id
        assert!(
            del_args.iter().any(|x| x == "/TN"),
            "/TN flag missing in delete call: {del_args:?}"
        );
        assert!(
            del_args.iter().any(|x| x.contains("ws1")),
            "task name containing 'ws1' missing in delete call: {del_args:?}"
        );
    }

    /// #3: install must propagate non-zero exit from schtasks /Create as an error.
    #[test]
    fn tasksched_install_fails_when_schtasks_returns_nonzero() {
        // Fail when schtasks is called with "/Create" as an argument
        let runner = FakeRunner::failing("schtasks", "/Create");
        let sched = TaskSched { runner };
        let task = sample_task("ws_fail");

        let result = sched.install(&task);
        assert!(
            result.is_err(),
            "install should fail when schtasks /Create returns non-zero"
        );
        let msg = format!("{}", result.unwrap_err());
        assert!(
            msg.contains("schtasks"),
            "error should mention schtasks: {msg}"
        );
    }

    // ---- D: xml_escape tests ----

    #[test]
    fn xml_escape_ampersand_in_exe_produces_amp_entity() {
        let escaped = xml_escape("/usr/local/bin/foo&bar");
        assert!(
            escaped.contains("&amp;"),
            "expected &amp; entity: {escaped}"
        );
        assert!(!escaped.contains("&b"), "bare & must not appear: {escaped}");
    }

    #[test]
    fn xml_escape_lt_gt_quote() {
        assert_eq!(xml_escape("<tag>"), "&lt;tag&gt;");
        assert_eq!(xml_escape("\"hello\""), "&quot;hello&quot;");
    }

    #[test]
    fn render_plist_escapes_special_chars_in_exe() {
        let trigger = LaunchdTrigger::Calendar {
            hour: Some(9),
            minute: Some(0),
            weekday: None,
        };
        let plist = Launchd::render_plist("my-task", "/path/to/foo&bar", &trigger);
        assert!(
            plist.contains("&amp;"),
            "plist must contain &amp; entity: {plist}"
        );
        assert!(
            !plist.contains("&b"),
            "plist must not contain bare & followed by b: {plist}"
        );
    }
    #[test]
    fn every_os_registration_keeps_the_explicit_product_store() {
        let temp = tempfile::tempdir().unwrap();
        let task_root = temp.path().join("profile & spaces").join("schedules");
        #[cfg(unix)]
        {
            let launchd = Launchd {
                root: temp.path().join("launchd"),
                runner: FakeRunner::new(),
            };
            launchd
                .install_at(&sample_task("root-test"), &task_root)
                .unwrap();
            let plist = std::fs::read_to_string(launchd.plist_path("root-test")).unwrap();
            assert!(plist.contains("<string>--store</string>"));
            // Its shell finds the person's tools.
            let path = xml_escape(&std::env::var("PATH").unwrap());
            assert!(plist.contains(&format!("<key>PATH</key>\n\t\t<string>{path}</string>")));
            let bare = without_environment(&plist);
            assert!(!bare.contains("PATH") && bare.contains("--store"), "{bare}");
            assert_eq!(without_environment(&bare), bare);
            assert!(plist.contains("profile &amp; spaces"));
        }
        let systemd = SystemdTimer {
            root: temp.path().join("systemd"),
            runner: FakeRunner::new(),
        };
        systemd
            .install_at(&sample_task("root-test"), &task_root)
            .unwrap();
        let service = std::fs::read_to_string(systemd.service_path("root-test")).unwrap();
        assert!(service.contains("--store \""));
        assert!(service.contains("profile & spaces"));
        assert!(service.contains("\nEnvironment=\"PATH="), "{service}");
        let runner = FakeRunner::new();
        let windows = TaskSched {
            runner: runner.clone(),
        };
        windows
            .install_at(&sample_task("root-test"), &task_root)
            .unwrap();
        let calls = runner.calls();
        let command = calls
            .iter()
            .flat_map(|(_, args)| args.windows(2))
            .find(|pair| pair[0] == "/TR")
            .unwrap();
        assert!(command[1].contains("--store \""));
        assert!(command[1].contains("profile & spaces"));
    }
    #[test]
    fn a_registration_file_is_not_reported_as_active_when_os_query_fails() {
        let temp = tempfile::tempdir().unwrap();
        let scheduler = SystemdTimer {
            root: temp.path().to_path_buf(),
            runner: FakeRunner::failing("systemctl", "is-enabled"),
        };
        scheduler.install(&sample_task("query-test")).unwrap();
        assert!(matches!(
            scheduler.status("query-test"),
            InstallState::Unknown(_)
        ));
    }
}

#[cfg(any(test, target_os = "macos"))]
impl Launchd {
    fn install_in(
        &self,
        task: &ScheduleTask,
        task_root: Option<&std::path::Path>,
    ) -> anyhow::Result<()> {
        #[cfg(not(unix))]
        {
            // Nothing here runs launchd: the body below is unix-only, so the
            // parameters are read only there. Silencing them here keeps one
            // function rather than two near-identical ones.
            let _ = (task, task_root);
            anyhow::bail!("launchd is only available on macOS/Unix");
        }
        #[cfg(unix)]
        {
            let trigger = launchd_calendar(&task.schedule)?;
            let exe = execution_binary()?;
            let exe_str = exe.to_string_lossy();
            let mut plist_content = Self::render_plist(&task.id, &exe_str, &trigger);
            if let Some(root) = task_root {
                plist_content = plist_content.replacen(
                    "\t</array>",
                    &format!(
                        "\t\t<string>--store</string>\n\t\t<string>{}</string>\n\t</array>",
                        xml_escape(&root.to_string_lossy())
                    ),
                    1,
                );
            }
            std::fs::create_dir_all(&self.root)?;
            let path = self.plist_path(&task.id);
            if self.is_running(&task.id) {
                if std::fs::read_to_string(&path).is_ok_and(|saved| {
                    without_environment(&saved) == without_environment(&plist_content)
                }) {
                    return Ok(());
                }
                anyhow::bail!(
                    "the task is running, and registering its new rule would end the run; \
                     repair the registration when it has finished"
                );
            }
            std::fs::write(&path, plist_content)?;
            let uid = get_uid();
            let label = Self::label(&task.id);
            // Best-effort bootout before bootstrap to make install idempotent.
            // If the service is not currently loaded, bootout returns an error which
            // we intentionally ignore.
            let _ = self.runner.run(
                "launchctl",
                &["bootout".to_string(), format!("gui/{uid}/{label}")],
            );
            launchd_bootstrap(self.runner.as_ref(), &path)
        }
    }
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
impl SystemdTimer {
    fn install_in(
        &self,
        task: &ScheduleTask,
        task_root: Option<&std::path::Path>,
    ) -> anyhow::Result<()> {
        let cal = systemd_calendar(&task.schedule)?;
        if matches!(cal, OnCalendar::Interval(_)) && self.timer_path(&task.id).exists() {
            // Restart only the timer's activation baseline when changing its
            // rule. Never stop a service/job that is already running.
            run_checked(
                self.runner.as_ref(),
                "systemctl",
                &["--user".into(), "stop".into(), Self::timer_name(&task.id)],
            )?;
        }
        let exe = execution_binary()?;
        let exe_str = exe.to_string_lossy();
        std::fs::create_dir_all(&self.root)?;
        let mut service = Self::render_service(&task.id, &exe_str);
        if let Some(root) = task_root {
            let quoted = root
                .to_string_lossy()
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%")
                .replace('$', "$$");
            service = service.replace(
                &format!(" schedule run {}\n", task.id),
                &format!(" schedule run {} --store \"{quoted}\"\n", task.id),
            );
        }
        std::fs::write(self.service_path(&task.id), service)?;
        std::fs::write(
            self.timer_path(&task.id),
            Self::render_timer(&task.id, &cal),
        )?;
        run_checked(
            self.runner.as_ref(),
            "systemctl",
            &["--user".to_string(), "daemon-reload".to_string()],
        )?;
        run_checked(
            self.runner.as_ref(),
            "systemctl",
            &[
                "--user".to_string(),
                "enable".to_string(),
                "--now".to_string(),
                Self::timer_name(&task.id),
            ],
        )?;
        Ok(())
    }
}

#[cfg(any(test, target_os = "windows"))]
impl TaskSched {
    fn install_in(
        &self,
        task: &ScheduleTask,
        task_root: Option<&std::path::Path>,
    ) -> anyhow::Result<()> {
        let exe = execution_binary()?;
        let exe_str = exe.to_string_lossy();
        let mut tr = format!("\"{}\" schedule run {}", exe_str, task.id);
        if let Some(root) = task_root {
            tr.push_str(&format!(" --store \"{}\"", root.to_string_lossy()));
        }
        let tn = Self::task_name(&task.id);
        let sched_args = schtasks_args(&task.schedule)?;
        let mut args = vec![
            "/Create".to_string(),
            "/F".to_string(),
            "/TN".to_string(),
            tn,
            "/TR".to_string(),
            tr,
        ];
        args.extend(sched_args);
        run_checked(self.runner.as_ref(), "schtasks", &args)?;
        // Windows' own defaults: never on battery, stopped when the plug is pulled, and a
        // time the computer slept through is skipped. `schtasks` has no options for them.
        // Best effort: without this the task is there, as it always was.
        let _ = self.runner.run(
            "powershell",
            &[
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                format!(
                    "Set-ScheduledTask -TaskPath '\\atomcode\\schedule\\' -TaskName '{}' -Settings \
                     (New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries \
                     -DontStopIfGoingOnBatteries -StartWhenAvailable)",
                    task.id.replace('\'', "''")
                ),
            ],
        );
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod command_liveness_tests {
    use super::*;
    #[test]
    fn an_unresponsive_scheduler_command_is_terminated_and_reaped() {
        let error = RealCommandRunner
            .run_with_timeout(
                "/bin/sleep",
                &["60".into()],
                std::time::Duration::from_millis(20),
            )
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }
}

#[cfg(test)]
mod manual_follow_up_tests {
    use super::*;
    #[test]
    fn event_only_follow_ups_cannot_be_registered_as_recurring_jobs() {
        assert!(systemd_calendar(&Schedule::Manual).is_err());
        assert!(launchd_calendar(&Schedule::Manual).is_err());
        assert!(schtasks_args(&Schedule::Manual).is_err());
    }
}
