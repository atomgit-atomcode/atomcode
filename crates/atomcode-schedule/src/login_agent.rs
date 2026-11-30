//! Per-user login agents: a long-running program the OS starts when the user
//! logs in and keeps running after the terminal that installed it is closed.
//!
//! Unlike [`crate::os::OsScheduler`] (calendar triggers that run a task and
//! exit), a login agent is one resident process. Everything is user-level:
//! a LaunchAgent on macOS, a `systemd --user` unit on Linux, and the HKCU
//! `Run` key on Windows (a logon task through `schtasks` usually needs an
//! elevated prompt). Only launchd and systemd restart the agent, and only
//! after it crashed: an agent that exits with an error (its port is taken)
//! would otherwise be restarted forever.

#[cfg(any(test, target_os = "macos"))]
use crate::os::get_uid;
#[cfg(any(test, not(target_os = "windows")))]
use crate::os::{query_registration, run_checked};
use crate::os::{CommandRunner, InstallState};
use std::path::PathBuf;
use std::sync::Arc;

/// What the OS should start at login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Environment the agent starts with. launchd and systemd give a login
    /// agent almost nothing (macOS: `PATH=/usr/bin:/bin:/usr/sbin:/sbin`), so
    /// the installer passes what the agent's tools need. Ignored on Windows,
    /// where a `Run` entry inherits the user's environment.
    pub env: Vec<(String, String)>,
    /// Working directory of the agent. Ignored on Windows: the program
    /// written to the `Run` key chooses its own.
    pub working_dir: PathBuf,
    /// stdout and stderr of the agent. Ignored on Windows: the program written
    /// to the `Run` key redirects its own output.
    pub log: PathBuf,
}

pub trait LoginAgent {
    /// Register the agent and (re)start it, so a reinstall runs the new spec.
    fn install(&self, spec: &AgentSpec) -> anyhow::Result<()>;
    /// The registration exactly as the OS holds it (the plist, the unit
    /// file, the `Run` value), or `None` when not registered. A failed
    /// reinstall puts this back with [`Self::restore`] instead of rebuilding
    /// it from the current version's spec, which an older binary may not
    /// understand.
    fn saved(&self) -> anyhow::Result<Option<String>>;
    /// Register exactly `saved`, as returned by [`Self::saved`], and
    /// (re)start it.
    fn restore(&self, saved: &str) -> anyhow::Result<()>;
    /// Stop the agent and remove its registration. Not registered is success.
    fn uninstall(&self) -> anyhow::Result<()>;
    fn status(&self) -> InstallState;
}

// ---- LaunchAgent (macOS) ----

#[cfg(any(test, target_os = "macos"))]
pub struct LaunchAgent {
    pub root: PathBuf,
    pub name: String,
    pub runner: Arc<dyn CommandRunner + Send + Sync>,
}

#[cfg(any(test, target_os = "macos"))]
impl LaunchAgent {
    fn label(&self) -> String {
        format!("com.atomcode.{}", self.name)
    }

    fn plist_path(&self) -> PathBuf {
        self.root.join(format!("{}.plist", self.label()))
    }

    fn render_plist(label: &str, spec: &AgentSpec) -> String {
        use crate::os::xml_escape;
        let mut args = format!(
            "\t\t<string>{}</string>\n",
            xml_escape(&spec.program.to_string_lossy())
        );
        for arg in &spec.args {
            args.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(arg)));
        }
        let mut env = String::new();
        for (key, value) in &spec.env {
            env.push_str(&format!(
                "\t\t<key>{}</key>\n\t\t<string>{}</string>\n",
                xml_escape(key),
                xml_escape(value)
            ));
        }
        let log = xml_escape(&spec.log.to_string_lossy());
        let cwd = xml_escape(&spec.working_dir.to_string_lossy());
        let label = xml_escape(label);
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
{args}	</array>
	<key>EnvironmentVariables</key>
	<dict>
{env}	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>WorkingDirectory</key>
	<string>{cwd}</string>
	<key>KeepAlive</key>
	<dict>
		<key>Crashed</key>
		<true/>
	</dict>
	<key>ThrottleInterval</key>
	<integer>30</integer>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#
        )
    }
}

#[cfg(any(test, target_os = "macos"))]
impl LoginAgent for LaunchAgent {
    fn install(&self, spec: &AgentSpec) -> anyhow::Result<()> {
        self.restore(&Self::render_plist(&self.label(), spec))
    }

    fn saved(&self) -> anyhow::Result<Option<String>> {
        match std::fs::read_to_string(self.plist_path()) {
            Ok(plist) => Ok(Some(plist)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn restore(&self, saved: &str) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        let path = self.plist_path();
        std::fs::write(&path, saved)?;
        let target = format!("gui/{}/{}", get_uid(), self.label());
        // Unloading stops a running copy; not loaded is fine.
        let _ = self
            .runner
            .run("launchctl", &["bootout".to_string(), target]);
        let bootstrap = [
            "bootstrap".to_string(),
            format!("gui/{}", get_uid()),
            path.to_string_lossy().to_string(),
        ];
        // `bootout` returns before the old job is gone; bootstrapping the same
        // label meanwhile fails with an I/O error, so give it a moment.
        let mut attempt = 0;
        loop {
            match run_checked(self.runner.as_ref(), "launchctl", &bootstrap) {
                Ok(()) => return Ok(()),
                Err(_) if attempt < 5 => {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn uninstall(&self) -> anyhow::Result<()> {
        let path = self.plist_path();
        if !path.exists() {
            return Ok(());
        }
        let _ = self.runner.run(
            "launchctl",
            &[
                "bootout".to_string(),
                format!("gui/{}/{}", get_uid(), self.label()),
            ],
        );
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn status(&self) -> InstallState {
        if !self.plist_path().exists() {
            return InstallState::Missing;
        }
        query_registration(
            self.runner.as_ref(),
            "launchctl",
            &[
                "print".into(),
                format!("gui/{}/{}", get_uid(), self.label()),
            ],
        )
    }
}

// ---- systemd user unit (Linux) ----

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
pub struct SystemdUserService {
    pub root: PathBuf,
    pub name: String,
    pub runner: Arc<dyn CommandRunner + Send + Sync>,
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
impl SystemdUserService {
    fn unit_name(&self) -> String {
        format!("atomcode-{}.service", self.name)
    }

    fn unit_path(&self) -> PathBuf {
        self.root.join(self.unit_name())
    }

    /// A double-quoted unit-file word: quotes and backslashes escaped, `%`
    /// (specifiers) and `$` (variable expansion in ExecStart) doubled.
    fn quoted(word: &str) -> String {
        let escaped = word
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$");
        format!("\"{escaped}\"")
    }

    fn render_unit(name: &str, spec: &AgentSpec) -> String {
        let mut exec = Self::quoted(&spec.program.to_string_lossy());
        for arg in &spec.args {
            exec.push(' ');
            exec.push_str(&Self::quoted(arg));
        }
        let mut env = String::new();
        for (key, value) in &spec.env {
            // `Environment=` takes no `$` expansion, only `%` specifiers.
            let assignment = format!("{key}={value}")
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%");
            env.push_str(&format!("Environment=\"{assignment}\"\n"));
        }
        let log = spec.log.to_string_lossy().replace('%', "%%");
        // A path, not a command word: taken whole, only specifiers expand.
        let cwd = spec.working_dir.to_string_lossy().replace('%', "%%");
        format!(
            "[Unit]\nDescription=AtomCode {name}\n\n\
             [Service]\nExecStart={exec}\n{env}WorkingDirectory={cwd}\n\
             Restart=on-abnormal\nRestartSec=30\n\
             StandardOutput=append:{log}\nStandardError=append:{log}\n\n\
             [Install]\nWantedBy=default.target\n"
        )
    }

    fn systemctl(&self, args: &[&str]) -> anyhow::Result<()> {
        let mut all = vec!["--user".to_string()];
        all.extend(args.iter().map(|a| a.to_string()));
        run_checked(self.runner.as_ref(), "systemctl", &all)
    }
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "windows"))))]
impl LoginAgent for SystemdUserService {
    fn install(&self, spec: &AgentSpec) -> anyhow::Result<()> {
        self.restore(&Self::render_unit(&self.name, spec))
    }

    fn saved(&self) -> anyhow::Result<Option<String>> {
        match std::fs::read_to_string(self.unit_path()) {
            Ok(unit) => Ok(Some(unit)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn restore(&self, saved: &str) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        std::fs::write(self.unit_path(), saved)?;
        let unit = self.unit_name();
        self.systemctl(&["daemon-reload"])?;
        self.systemctl(&["enable", &unit])?;
        // `enable --now` leaves an already running copy on the old binary.
        self.systemctl(&["restart", &unit])
    }

    fn uninstall(&self) -> anyhow::Result<()> {
        let path = self.unit_path();
        if !path.exists() {
            return Ok(());
        }
        let disabled = self.systemctl(&["disable", "--now", &self.unit_name()]);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let reloaded = self.systemctl(&["daemon-reload"]);
        disabled?;
        reloaded
    }

    fn status(&self) -> InstallState {
        if !self.unit_path().exists() {
            return InstallState::Missing;
        }
        query_registration(
            self.runner.as_ref(),
            "systemctl",
            &["--user".into(), "is-enabled".into(), self.unit_name()],
        )
    }
}

// ---- HKCU Run key (Windows) ----

#[cfg(any(test, target_os = "windows"))]
pub struct RunKey {
    pub name: String,
    pub runner: Arc<dyn CommandRunner + Send + Sync>,
}

#[cfg(any(test, target_os = "windows"))]
impl RunKey {
    const KEY: &'static str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

    fn value_name(&self) -> String {
        format!("AtomCode-{}", self.name)
    }

    /// The data of `name` in `reg query` output, a line such as
    /// `    AtomCode-webui    REG_SZ    "C:\…\atomcode.exe" webui`. The type
    /// token is not translated, so this does not depend on the system language.
    fn value_from_query(stdout: &str, name: &str) -> Option<String> {
        stdout.lines().find_map(|line| {
            let rest = line.trim_start().strip_prefix(name)?;
            let (_, data) = rest.split_once("REG_SZ")?;
            Some(data.trim().to_string())
        })
    }

    /// Windows reads at most this many characters of a `Run` value.
    const MAX_COMMAND_LINE: usize = 260;

    /// The command line stored in the key: the program always quoted, an
    /// argument only when it holds a space or is empty (every character counts
    /// against [`Self::MAX_COMMAND_LINE`]).
    fn command_line(spec: &AgentSpec) -> String {
        let mut line = format!("\"{}\"", spec.program.to_string_lossy());
        for arg in &spec.args {
            if arg.is_empty() || arg.contains([' ', '\t']) {
                line.push_str(&format!(" \"{arg}\""));
            } else {
                line.push(' ');
                line.push_str(arg);
            }
        }
        line
    }
}

#[cfg(any(test, target_os = "windows"))]
impl LoginAgent for RunKey {
    /// Registers the entry only. Starting it now is the installer's job: the
    /// key is read at logon and there is no service manager to ask.
    fn install(&self, spec: &AgentSpec) -> anyhow::Result<()> {
        self.restore(&Self::command_line(spec))
    }

    fn saved(&self) -> anyhow::Result<Option<String>> {
        let args = [
            "query".to_string(),
            Self::KEY.to_string(),
            "/v".to_string(),
            self.value_name(),
        ];
        let output = self.runner.run("reg", &args)?;
        if output.status.code() == Some(1) {
            return Ok(None);
        }
        if !output.status.success() {
            anyhow::bail!("reg: {}", String::from_utf8_lossy(&output.stderr));
        }
        Self::value_from_query(&String::from_utf8_lossy(&output.stdout), &self.value_name())
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("reg query 的输出里没有 {}", self.value_name()))
    }

    fn restore(&self, command: &str) -> anyhow::Result<()> {
        let command = command.to_string();
        let length = command.chars().count();
        if length > Self::MAX_COMMAND_LINE {
            anyhow::bail!(
                "登录项命令有 {length} 个字符，超过 Windows 的 {} 个字符上限：{command}",
                Self::MAX_COMMAND_LINE
            );
        }
        crate::os::run_checked(
            self.runner.as_ref(),
            "reg",
            &[
                "add".into(),
                Self::KEY.into(),
                "/v".into(),
                self.value_name(),
                "/t".into(),
                "REG_SZ".into(),
                "/d".into(),
                command,
                "/f".into(),
            ],
        )
    }

    fn uninstall(&self) -> anyhow::Result<()> {
        if self.status() == InstallState::Missing {
            return Ok(());
        }
        crate::os::run_checked(
            self.runner.as_ref(),
            "reg",
            &[
                "delete".into(),
                Self::KEY.into(),
                "/v".into(),
                self.value_name(),
                "/f".into(),
            ],
        )
    }

    fn status(&self) -> InstallState {
        let args = [
            "query".to_string(),
            Self::KEY.to_string(),
            "/v".to_string(),
            self.value_name(),
        ];
        match self.runner.run("reg", &args) {
            Ok(output) if output.status.success() => InstallState::Installed,
            // `reg query` exits 1 when the value does not exist.
            Ok(output) if output.status.code() == Some(1) => InstallState::Missing,
            Ok(output) => {
                InstallState::Unknown(format!("reg: {}", String::from_utf8_lossy(&output.stderr)))
            }
            Err(error) => InstallState::Unknown(format!("reg: {error}")),
        }
    }
}

// ---- current() — platform selector ----

/// The login agent named `name` for this platform.
pub fn current(name: &str) -> anyhow::Result<Box<dyn LoginAgent + Send + Sync>> {
    let runner: Arc<dyn CommandRunner + Send + Sync> = Arc::new(crate::os::RealCommandRunner);
    #[cfg(target_os = "macos")]
    {
        let root = dirs::home_dir()
            .ok_or_else(|| anyhow::anyhow!("cannot determine home directory"))?
            .join("Library/LaunchAgents");
        Ok(Box::new(LaunchAgent {
            root,
            name: name.to_string(),
            runner,
        }))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(RunKey {
            name: name.to_string(),
            runner,
        }))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let root = dirs::config_dir()
            .ok_or_else(|| anyhow::anyhow!("cannot determine config directory"))?
            .join("systemd/user");
        Ok(Box::new(SystemdUserService {
            root,
            name: name.to_string(),
            runner,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Output;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        exit: Mutex<i32>,
    }

    fn output(code: i32) -> Output {
        #[cfg(unix)]
        let status = std::os::unix::process::ExitStatusExt::from_raw(code << 8);
        #[cfg(windows)]
        let status = std::os::windows::process::ExitStatusExt::from_raw(code as u32);
        Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    impl CommandRunner for Recorder {
        fn run(&self, program: &str, args: &[String]) -> std::io::Result<Output> {
            self.calls
                .lock()
                .unwrap()
                .push((program.to_string(), args.to_vec()));
            Ok(output(*self.exit.lock().unwrap()))
        }
    }

    fn spec() -> AgentSpec {
        AgentSpec {
            program: PathBuf::from("/opt/a&b/atomcode"),
            args: vec!["daemon".into(), "--port".into(), "13457".into()],
            env: vec![("PATH".into(), "/usr/local/bin:/usr/bin".into())],
            working_dir: PathBuf::from("/Users/a"),
            log: PathBuf::from("/tmp/webui.log"),
        }
    }

    #[test]
    fn a_launch_agent_keeps_running_and_starts_at_login() {
        let plist = LaunchAgent::render_plist("com.atomcode.webui", &spec());
        assert!(plist.contains("<string>/opt/a&amp;b/atomcode</string>"));
        assert!(plist.contains("<string>daemon</string>\n\t\t<string>--port</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n\t<true/>"));
        assert!(plist.contains("<key>Crashed</key>\n\t\t<true/>"));
        assert!(
            !plist.contains("SuccessfulExit"),
            "an error exit is not restarted"
        );
        assert!(plist.contains("<key>WorkingDirectory</key>\n\t<string>/Users/a</string>"));
        assert!(plist.contains("<key>PATH</key>\n\t\t<string>/usr/local/bin:/usr/bin</string>"));
        assert!(plist.contains("<key>StandardErrorPath</key>\n\t<string>/tmp/webui.log</string>"));
    }

    #[test]
    fn reinstalling_a_launch_agent_replaces_the_running_copy() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(Recorder::default());
        let agent = LaunchAgent {
            root: dir.path().to_path_buf(),
            name: "webui".into(),
            runner: runner.clone(),
        };
        agent.install(&spec()).unwrap();
        assert!(dir.path().join("com.atomcode.webui.plist").is_file());
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls[0].1[0], "bootout");
        assert_eq!(calls[1].1[0], "bootstrap");
    }

    #[test]
    fn an_unregistered_launch_agent_uninstalls_without_running_anything() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(Recorder::default());
        let agent = LaunchAgent {
            root: dir.path().to_path_buf(),
            name: "webui".into(),
            runner: runner.clone(),
        };
        agent.uninstall().unwrap();
        assert_eq!(agent.status(), InstallState::Missing);
        assert!(runner.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_systemd_unit_restarts_on_failure_and_quotes_its_words() {
        let mut s = spec();
        s.args.push("100%".into());
        let unit = SystemdUserService::render_unit("webui", &s);
        assert!(unit.contains(
            "ExecStart=\"/opt/a&b/atomcode\" \"daemon\" \"--port\" \"13457\" \"100%%\"\n"
        ));
        assert!(unit.contains("Environment=\"PATH=/usr/local/bin:/usr/bin\"\n"));
        assert!(
            unit.contains("Restart=on-abnormal\n"),
            "an error exit is not restarted"
        );
        assert!(unit.contains("WorkingDirectory=/Users/a\n"));
        assert!(unit.contains("WantedBy=default.target\n"));
    }

    #[test]
    fn installing_a_systemd_unit_restarts_it_onto_the_new_binary() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(Recorder::default());
        let agent = SystemdUserService {
            root: dir.path().to_path_buf(),
            name: "webui".into(),
            runner: runner.clone(),
        };
        agent.install(&spec()).unwrap();
        assert!(dir.path().join("atomcode-webui.service").is_file());
        let verbs: Vec<String> = runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, a)| a[1].clone())
            .collect();
        assert_eq!(verbs, ["daemon-reload", "enable", "restart"]);
    }

    #[test]
    fn a_run_key_entry_quotes_only_what_needs_it() {
        let line = RunKey::command_line(&AgentSpec {
            program: PathBuf::from(r"C:\Users\A B\atomcode.exe"),
            args: vec!["webui".into(), "--resident-launch".into(), "a b".into()],
            env: Vec::new(),
            working_dir: PathBuf::new(),
            log: PathBuf::new(),
        });
        assert_eq!(
            line,
            r#""C:\Users\A B\atomcode.exe" webui --resident-launch "a b""#
        );
    }

    #[test]
    fn a_saved_run_value_reads_back_from_reg_query() {
        let stdout = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\r\n    \
                      AtomCode-webui-1a2b    REG_SZ    \"C:\\A B\\atomcode.exe\" webui --resident-home \"C:\\h\"\r\n\r\n";
        assert_eq!(
            RunKey::value_from_query(stdout, "AtomCode-webui-1a2b").as_deref(),
            Some(r#""C:\A B\atomcode.exe" webui --resident-home "C:\h""#)
        );
        assert_eq!(RunKey::value_from_query(stdout, "AtomCode-other"), None);
    }

    #[test]
    fn a_saved_launch_agent_is_restored_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Arc::new(Recorder::default());
        let agent = LaunchAgent {
            root: dir.path().to_path_buf(),
            name: "webui".into(),
            runner,
        };
        assert_eq!(agent.saved().unwrap(), None);
        agent.restore("<plist>old version</plist>").unwrap();
        assert_eq!(
            agent.saved().unwrap().as_deref(),
            Some("<plist>old version</plist>")
        );
    }

    #[test]
    fn a_run_key_entry_windows_would_cut_short_is_refused() {
        let runner = Arc::new(Recorder::default());
        let agent = RunKey {
            name: "webui".into(),
            runner: runner.clone(),
        };
        let long = format!(r"C:\{}\atomcode.exe", "d".repeat(260));
        let error = agent
            .install(&AgentSpec {
                program: PathBuf::from(long),
                args: vec!["webui".into()],
                env: Vec::new(),
                working_dir: PathBuf::new(),
                log: PathBuf::new(),
            })
            .unwrap_err();
        assert!(error.to_string().contains("260"), "{error}");
        assert!(
            runner.calls.lock().unwrap().is_empty(),
            "nothing registered"
        );
    }

    #[test]
    fn a_missing_run_key_value_reads_as_not_installed() {
        let runner = Arc::new(Recorder::default());
        *runner.exit.lock().unwrap() = 1;
        let agent = RunKey {
            name: "webui".into(),
            runner: runner.clone(),
        };
        assert_eq!(agent.status(), InstallState::Missing);
        agent.uninstall().unwrap();
        assert!(
            runner
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|(_, a)| a[0] == "query"),
            "nothing was deleted"
        );
    }
}
