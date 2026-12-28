//! Platform-specific process utilities (console-window suppression, shell-command
//! construction, UTF-8 locale, admin check). Consumed here plus by the CLI/TUI drivers.
//!
//! On Windows, a GUI / **console-less** parent (the atomcode-daemon behind
//! clawbot/OpenClaw) that spawns a console program (cmd.exe, git, ast-grep, a
//! language server, …) makes Windows allocate a *fresh* console window for the
//! child — it flashes on the desktop every turn. A TUI parent does NOT show
//! this because the child inherits the TUI's existing console. `CREATE_NO_WINDOW`
//! tells Windows not to allocate one at all, fixing the daemon case without
//! affecting the TUI.
//!
//! NOTE: `creation_flags` is set-only — std cannot read it back — so this flag
//! is not unit-testable off Windows; coverage here is structural (the spawn path
//! routes through this helper) and the behavior must be verified on a Windows build.

/// Apply `CREATE_NO_WINDOW` to a `tokio::process::Command` on Windows; no-op
/// elsewhere. `tokio`'s `creation_flags` is an inherent method on Windows, so
/// (unlike the `_sync` std variant) no `CommandExt` import is needed.
#[cfg(target_os = "windows")]
pub fn suppress_console_window(cmd: &mut tokio::process::Command) {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
pub fn suppress_console_window(_cmd: &mut tokio::process::Command) {}

/// Apply `CREATE_NO_WINDOW` to a `std::process::Command` on Windows; no-op
/// elsewhere. The std `creation_flags` requires `CommandExt` in scope.
#[cfg(target_os = "windows")]
pub fn suppress_console_window_sync(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
pub fn suppress_console_window_sync(_cmd: &mut std::process::Command) {}

/// RAII owner of a Windows Job Object configured with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Every process assigned to the job —
/// and every process THOSE spawn — dies when either [`JobHandle::terminate`]
/// runs or the last handle to the job closes (this guard dropping, INCLUDING
/// when the atomcode process itself is killed and the OS closes its handles).
///
/// Why: on Windows the Bash tool's only cleanup is `kill_on_drop`, which
/// terminates the direct child (`cmd.exe` / Git Bash) but NOT its descendants.
/// A timed-out `mvn compile` orphans the `java` compiler JVM (and pipeline
/// sub-shells / busybox applets); the JVM keeps burning CPU and holds `target/`
/// locks, so the next compile is slower and also times out → a runaway that
/// pins the machine. The job makes the whole tree reapable in one call and,
/// via kill-on-close, guarantees nothing survives atomcode itself.
#[cfg(target_os = "windows")]
pub struct JobHandle {
    handle: windows_sys::Win32::Foundation::HANDLE,
    cancellation: std::sync::OnceLock<Result<JobCancellation, String>>,
}

#[cfg(windows)]
struct JobCancellation {
    total_processes: u32,
    members: Vec<std::os::windows::io::OwnedHandle>,
}

// The HANDLE is an opaque kernel handle; safe to move/share across the threads
// of tokio's multithreaded runtime.
#[cfg(target_os = "windows")]
unsafe impl Send for JobHandle {}
#[cfg(target_os = "windows")]
unsafe impl Sync for JobHandle {}

#[cfg(target_os = "windows")]
impl JobHandle {
    /// Terminate every process in the job (children and grandchildren).
    /// Idempotent — a job whose processes already exited terminates to a no-op.
    pub fn terminate(&self) -> bool {
        self.terminate_checked().is_ok()
    }

    fn terminate_checked(&self) -> std::io::Result<()> {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        // Exit code 1: the tree was force-killed, not a clean exit.
        if unsafe { TerminateJobObject(self.handle, 1) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn accounting(
        &self,
    ) -> std::io::Result<
        windows_sys::Win32::System::JobObjects::JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    > {
        use windows_sys::Win32::System::JobObjects::{
            JobObjectBasicAccountingInformation, QueryInformationJobObject,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        };
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            QueryInformationJobObject(
                self.handle,
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info)
    }

    fn cancellation_snapshot(&self) -> std::io::Result<JobCancellation> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::Foundation::ERROR_MORE_DATA;
        use windows_sys::Win32::System::JobObjects::{
            IsProcessInJob, JobObjectBasicProcessIdList, QueryInformationJobObject,
            JOBOBJECT_BASIC_PROCESS_ID_LIST,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        };

        let total_processes = self.accounting()?.TotalProcesses;
        // The Win32 header is followed by a variable-length array of ULONG_PTR.
        // Use pointer-sized storage to maintain its alignment.
        let header_slots = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList)
            / std::mem::size_of::<usize>();
        let mut slots = 32;
        let member_ids = loop {
            let len = (header_slots + slots)
                .checked_mul(std::mem::size_of::<usize>())
                .and_then(|bytes| u32::try_from(bytes).ok())
                .ok_or_else(|| std::io::Error::other("shell job process list is too large"))?;
            let mut buffer = vec![0usize; header_slots + slots];
            let raw = buffer
                .as_mut_ptr()
                .cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle,
                    JobObjectBasicProcessIdList,
                    raw.cast(),
                    len,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_MORE_DATA as i32) {
                    return Err(err);
                }
                slots *= 2;
                continue;
            }
            let count = unsafe { (*raw).NumberOfProcessIdsInList } as usize;
            let assigned = unsafe { (*raw).NumberOfAssignedProcesses } as usize;
            if count > slots {
                return Err(std::io::Error::other("invalid shell job process count"));
            }
            if count < assigned {
                slots = assigned.max(slots * 2);
                continue;
            }
            buffer.truncate(header_slots + count);
            break buffer;
        };
        let members = member_ids
            .into_iter()
            .skip(header_slots)
            .map(|pid| unsafe {
                let raw = OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    u32::try_from(pid).map_err(std::io::Error::other)?,
                );
                if raw.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let handle = OwnedHandle::from_raw_handle(raw);
                let mut in_job = 0;
                if IsProcessInJob(handle.as_raw_handle(), self.handle, &mut in_job) == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if in_job == 0 {
                    return Err(std::io::Error::other(
                        "shell job member changed during cancellation",
                    ));
                }
                Ok(handle)
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        Ok(JobCancellation {
            total_processes,
            members,
        })
    }

    pub(crate) fn begin_confirmed_termination(&self) -> Result<(), String> {
        // Keep the original observation if a timeout handler is itself cancelled
        // after termination begins and the outer caller takes over the wait.
        self.cancellation
            .get_or_init(|| {
                let snapshot = self.cancellation_snapshot();
                self.terminate_checked().map_err(|err| err.to_string())?;
                snapshot.map_err(|err| err.to_string())
            })
            .as_ref()
            .map(|_| ())
            .map_err(Clone::clone)
    }

    pub(crate) fn termination_confirmed(&self) -> Result<bool, String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        let cancellation = self
            .cancellation
            .get()
            .ok_or("shell job termination was not requested")?
            .as_ref()
            .map_err(Clone::clone)?;
        // TerminateJobObject can remove members from accounting before their
        // process objects are signaled. Wait for each member we observed.
        for member in &cancellation.members {
            match unsafe { WaitForSingleObject(member.as_raw_handle(), 0) } {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => return Ok(false),
                _ => return Err(std::io::Error::last_os_error().to_string()),
            }
        }
        let info = self.accounting().map_err(|err| err.to_string())?;
        // A process created after enumeration may no longer be listed after
        // termination. Its lifetime count still prevents a false confirmation.
        if info.TotalProcesses != cancellation.total_processes {
            return Err(
                "shell job gained a process during cancellation; shutdown is unconfirmed".into(),
            );
        }
        Ok(info.ActiveProcesses == 0)
    }

    /// Let what the job's root left running outlive the job: clear
    /// `KILL_ON_JOB_CLOSE`, so closing the handle no longer kills it.
    ///
    /// For a root that **exited on its own**. Kill-on-close is how a timed-out
    /// or cancelled command's whole tree goes (the `mvn` → `java` orphans this
    /// job exists for), but it also reaped, the moment a command returned,
    /// every process the command started on purpose — `start /b`, `&`, a dev
    /// server — so on Windows an agent could not leave a server running at all,
    /// and spent turns finding out why. Unix already keeps them (the pgroup
    /// reaper is disarmed on a normal exit); this is the same, and it is what
    /// codex's job object does (`preserve_descendants`). [`Self::terminate`]
    /// still kills the tree after this, while the handle is held.
    pub fn preserve_descendants(&self) {
        use windows_sys::Win32::System::JobObjects::{
            JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        };
        if self.cancellation.get().is_some() {
            return;
        }
        unsafe {
            let info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            SetInformationJobObject(
                self.handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for JobHandle {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        // KILL_ON_JOB_CLOSE: closing the last handle terminates whatever is
        // still in the job, including when an atomcode crash closes the handle.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Start a batch command only after its descendants are guaranteed to inherit
/// the job. A failure drops the still-suspended, kill-on-drop child.
#[cfg(windows)]
pub(crate) fn spawn_batch_in_job(
    cmd: &mut tokio::process::Command,
) -> std::io::Result<(tokio::process::Child, JobHandle)> {
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

    let child = cmd
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .kill_on_drop(true)
        .spawn()?;
    let job = assign_child_to_kill_on_close_job(&child)
        .ok_or_else(|| std::io::Error::other("could not contain suspended shell in a job"))?;
    resume_initial_thread(
        child
            .id()
            .ok_or_else(|| std::io::Error::other("missing shell PID"))?,
    )?;
    Ok((child, job))
}

// Stable Rust does not expose the primary thread handle. Before any program
// code has run, find the suspended child's thread in the system snapshot.
#[cfg(windows)]
fn resume_initial_thread(pid: u32) -> std::io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let snapshot = OwnedHandle::from_raw_handle(raw);
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let mut found = Thread32First(snapshot.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32OwnerProcessID == pid {
                let raw = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if raw.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let thread = OwnedHandle::from_raw_handle(raw);
                return match ResumeThread(thread.as_raw_handle()) {
                    1 => Ok(()),
                    u32::MAX => Err(std::io::Error::last_os_error()),
                    _ => Err(std::io::Error::other(
                        "unexpected shell thread suspend count",
                    )),
                };
            }
            found = Thread32Next(snapshot.as_raw_handle(), &mut entry);
        }
        Err(std::io::Error::last_os_error())
    }
}

/// Assign `child` (and everything it later spawns) to a fresh kill-on-close Job
/// Object; return the guard to hold for the child's lifetime. `None` if any
/// Win32 call fails — the caller then relies on the pre-existing direct-child
/// `kill_on_drop`, which is no worse than before.
///
/// Tiny race: a grandchild spawned in the microseconds between `CreateProcess`
/// (inside `spawn`) and `AssignProcessToJobObject` here escapes the job. In
/// practice the shell takes milliseconds to initialise before it spawns
/// `mvn`/pipeline children, so assigning immediately after spawn captures them.
/// Fully closing the window would need `CREATE_SUSPENDED` + `ResumeThread`,
/// which tokio's `Child` doesn't expose.
#[cfg(target_os = "windows")]
pub fn assign_child_to_kill_on_close_job(child: &tokio::process::Child) -> Option<JobHandle> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    let proc_handle = child.raw_handle()? as HANDLE;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set_ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if set_ok == 0 || AssignProcessToJobObject(job, proc_handle) == 0 {
            CloseHandle(job);
            return None;
        }
        Some(JobHandle {
            handle: job,
            cancellation: std::sync::OnceLock::new(),
        })
    }
}

/// Best-effort fallback tree-kill for the rare case the Job Object couldn't be
/// created/assigned (so [`assign_child_to_kill_on_close_job`] returned `None`).
/// `taskkill /T` walks the live parent→child tree and force-kills all of it —
/// a defense-in-depth net so a job-setup failure still doesn't orphan a runaway
/// `mvn`/`java`. Fire-and-forget: spawned console-suppressed and not awaited (on
/// Windows a dropped `Child` handle leaves no zombie).
#[cfg(target_os = "windows")]
pub fn taskkill_tree(pid: u32) {
    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/T", "/F"]);
    suppress_console_window_sync(&mut cmd);
    let _ = cmd.spawn();
}

/// Force-kill a shell's whole descendant tree on Windows: terminate the Job
/// Object if it was set up, else fall back to `taskkill /T` rooted at `pid`
/// (the direct child). The single entry point every Bash spawn path calls, so
/// their Windows cleanup can't drift apart. `pid` is `None` only if the child
/// was already reaped (nothing to kill).
#[cfg(target_os = "windows")]
pub fn kill_windows_tree(job: &Option<JobHandle>, pid: Option<u32>) {
    match job {
        Some(job) => {
            job.terminate();
        }
        None => {
            if let Some(pid) = pid {
                taskkill_tree(pid);
            }
        }
    }
}

/// What a program's file may be called on Windows. An npm install puts `codex.cmd`
/// on `PATH`, beside a `codex` without an extension that only a Unix shell can run.
#[cfg(any(feature = "tools", feature = "mcp"))]
pub(crate) const WINDOWS_EXTENSIONS: &[&str] = &["exe", "cmd", "bat"];

/// The file that running `bin` by its bare name starts, `None` when `PATH` has none.
///
/// On Unix the file must have an execute bit: a plain data file named `codex` (a
/// download nobody `chmod`ed) is not a runnable agent.
#[cfg(any(feature = "tools", feature = "mcp"))]
pub(crate) fn find_on_path(bin: &str) -> Option<std::path::PathBuf> {
    find_in_path(bin, &std::env::var_os("PATH")?)
}

/// [`find_on_path`] in a `PATH` that is not this process's.
#[cfg(any(feature = "tools", feature = "mcp"))]
pub(crate) fn find_in_path(bin: &str, path: &std::ffi::OsStr) -> Option<std::path::PathBuf> {
    let dirs = std::env::split_paths(path);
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
#[cfg(any(feature = "tools", feature = "mcp"))]
pub(crate) fn find_in(
    dirs: impl Iterator<Item = std::path::PathBuf>,
    bin: &str,
    extensions: &[&str],
) -> Option<std::path::PathBuf> {
    dirs.flat_map(|dir| {
        extensions.iter().map(move |ext| match *ext {
            "" => dir.join(bin),
            ext => dir.join(format!("{bin}.{ext}")),
        })
    })
    .find(|file| is_executable_file(file))
}

#[cfg(all(unix, any(feature = "tools", feature = "mcp")))]
fn is_executable_file(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(all(not(unix), any(feature = "tools", feature = "mcp")))]
fn is_executable_file(path: &std::path::Path) -> bool {
    // On Windows executability is implied by the extension (probed above).
    path.is_file()
}

/// What to hand `Command::new` to start `command`. Windows completes a bare name with
/// `.exe` only, and npm installs `npx`, `sg` or a language server as a `.cmd`: named in
/// full, the standard library runs that through `cmd.exe` and quotes its arguments for it.
#[cfg(any(feature = "tools", feature = "mcp"))]
pub(crate) fn program_to_start(
    command: &str,
    path: Option<&std::ffi::OsStr>,
) -> std::path::PathBuf {
    let program = std::path::PathBuf::from(command);
    let bare = program.components().count() == 1 && program.extension().is_none();
    if !cfg!(windows) || !bare {
        return program;
    }
    path.and_then(|path| find_in_path(command, path))
        .or_else(|| find_on_path(command))
        .unwrap_or(program)
}

/// Build a shell command that runs `command` through the platform shell.
///
/// - Windows: `cmd.exe /C <command>` — the command string is passed via
///   `raw_arg` so cmd.exe receives it **verbatim**. Using the normal `.arg()`
///   would apply std's `CommandLineToArgvW` quoting, which cmd.exe does NOT
///   follow — embedded quotes / `%VAR%` / `^` etc. would be mangled. This
///   mirrors the spawn in `tool/bash.rs` (and `auth/oauth.rs`).
/// - Other: `sh -c <command>`.
///
/// Caller still chains env/stdio/`kill_on_drop` and `suppress_console_window`
/// as needed; this only fixes the program + command-string wiring.
#[cfg(target_os = "windows")]
pub fn shell_command(command: &str) -> tokio::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = tokio::process::Command::new("cmd.exe");
    cmd.arg("/C");
    cmd.as_std_mut().raw_arg(command);
    cmd
}

/// See the Windows variant above.
#[cfg(not(target_os = "windows"))]
pub fn shell_command(command: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c").arg(command);
    #[cfg(unix)]
    apply_utf8_locale_env(&mut cmd);
    cmd
}

/// Detect whether the current process is running with administrator/root
/// privileges.
///
/// - Windows: calls `CheckTokenMembership(NULL, BUILTIN\Administrators)`
///   which correctly handles UAC split-token (returns `false` when NOT
///   elevated). This is the recommended replacement for the deprecated
///   `IsUserAnAdmin()`.
/// - Unix: checks `geteuid() == 0` (root).
/// - Other platforms: returns `false` (safe default — a missed warning is
///   preferable to a false alarm).
#[cfg(target_os = "windows")]
pub fn is_running_as_admin() -> bool {
    use windows_sys::Win32::Security::{
        AllocateAndInitializeSid, CheckTokenMembership, FreeSid, PSID, SECURITY_NT_AUTHORITY,
        SID_IDENTIFIER_AUTHORITY,
    };

    unsafe {
        let mut sid: PSID = std::ptr::null_mut();
        let authority: SID_IDENTIFIER_AUTHORITY = SECURITY_NT_AUTHORITY;

        // S-1-5-32-544: BUILTIN\Administrators group.
        // Uses literal RIDs 32 (SECURITY_BUILTIN_DOMAIN_RID) and 544
        // (DOMAIN_ALIAS_RID_ADMINS) to avoid pulling in the
        // Win32_System_SystemServices feature flag.
        let result = AllocateAndInitializeSid(
            &authority, 2,   // nSubAuthorityCount
            32,  // SECURITY_BUILTIN_DOMAIN_RID
            544, // DOMAIN_ALIAS_RID_ADMINS
            0, 0, 0, 0, 0, 0, &mut sid,
        );

        if result == 0 {
            return false;
        }

        let mut is_member: i32 = 0;
        // NULL token handle = current thread's effective token
        if CheckTokenMembership(std::ptr::null_mut(), sid, &mut is_member) == 0 {
            FreeSid(sid);
            return false;
        }

        FreeSid(sid);

        is_member != 0
    }
}

#[cfg(unix)]
pub fn is_running_as_admin() -> bool {
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(any(target_os = "windows", unix)))]
pub fn is_running_as_admin() -> bool {
    false
}

#[cfg(all(test, unix))]
pub(crate) struct EnvVarGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(all(test, unix))]
impl EnvVarGuard {
    pub(crate) fn new(keys: &[&'static str]) -> Self {
        use std::sync::{Mutex, OnceLock};

        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let lock = LOCK.get_or_init(|| Mutex::new(())).lock().unwrap();
        let saved = keys
            .iter()
            .map(|&key| (key, std::env::var_os(key)))
            .collect();
        Self { saved, _lock: lock }
    }
}

#[cfg(all(test, unix))]
impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[cfg(target_os = "macos")]
const UTF8_CTYPE_FALLBACK: &str = "UTF-8";
#[cfg(target_os = "macos")]
const UTF8_LANG_FALLBACK: &str = "en_US.UTF-8";
#[cfg(target_os = "macos")]
const ALLOW_BARE_UTF8_CTYPE: bool = true;
#[cfg(all(unix, not(target_os = "macos")))]
const UTF8_CTYPE_FALLBACK: &str = "C.UTF-8";
#[cfg(all(unix, not(target_os = "macos")))]
const UTF8_LANG_FALLBACK: &str = "C.UTF-8";
#[cfg(all(unix, not(target_os = "macos")))]
const ALLOW_BARE_UTF8_CTYPE: bool = false;

#[cfg(unix)]
fn is_c_locale(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case("C") || trimmed.eq_ignore_ascii_case("POSIX")
}

#[cfg(unix)]
fn is_utf8_locale(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower.contains("utf-8") || lower.contains("utf8")
}

#[cfg(unix)]
fn is_bare_utf8_locale(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower == "utf-8" || lower == "utf8"
}

#[cfg(unix)]
pub(crate) fn normalize_utf8_locale_env(env: &mut std::collections::BTreeMap<String, String>) {
    let lc_all = env.get("LC_ALL").map(String::as_str);
    if lc_all.is_some_and(|value| is_utf8_locale(value) && !is_bare_utf8_locale(value)) {
        return;
    }
    if lc_all.is_some_and(|value| is_c_locale(value) || is_bare_utf8_locale(value)) {
        env.remove("LC_ALL");
    }

    let has_utf8_ctype = env.get("LC_CTYPE").is_some_and(|value| {
        is_utf8_locale(value) && (ALLOW_BARE_UTF8_CTYPE || !is_bare_utf8_locale(value))
    });
    if !has_utf8_ctype {
        env.insert("LC_CTYPE".to_string(), UTF8_CTYPE_FALLBACK.to_string());
    }

    let should_patch_lang = env
        .get("LANG")
        .map(|value| is_c_locale(value) || is_bare_utf8_locale(value))
        .unwrap_or(true);
    if should_patch_lang {
        env.insert("LANG".to_string(), UTF8_LANG_FALLBACK.to_string());
    }
}

#[cfg(unix)]
fn normalized_locale_env_from_process() -> std::collections::BTreeMap<String, String> {
    let mut env = std::collections::BTreeMap::new();
    for key in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Some(value) = std::env::var_os(key) {
            env.insert(key.to_string(), value.into_string().unwrap_or_default());
        }
    }
    normalize_utf8_locale_env(&mut env);
    env
}

/// Apply a UTF-8-capable locale to async subprocesses spawned from v2 capabilities.
#[cfg(unix)]
pub(crate) fn apply_utf8_locale_env(cmd: &mut tokio::process::Command) {
    let env = normalized_locale_env_from_process();
    for key in ["LC_ALL", "LC_CTYPE", "LANG"] {
        match env.get(key) {
            Some(value) => {
                cmd.env(key, value);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
}

/// Apply a UTF-8-capable locale to sync subprocesses spawned from v2 capabilities.
#[cfg(unix)]
#[cfg_attr(not(feature = "skills"), allow(dead_code))]
pub(crate) fn apply_utf8_locale_env_sync(cmd: &mut std::process::Command) {
    let env = normalized_locale_env_from_process();
    for key in ["LC_ALL", "LC_CTYPE", "LANG"] {
        match env.get(key) {
            Some(value) => {
                cmd.env(key, value);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
}

/// Hand memory that has been freed back to the system. glibc keeps what a long
/// session's load or request freed for later allocations, which for an idle
/// process can be more than it uses. Other allocators do this themselves, or
/// offer no way to ask; there this does nothing.
///
/// A process that holds little is left alone. For the others this takes
/// milliseconds, so it does not belong on a thread that must answer.
pub fn return_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        const WORTH_IT_BYTES: u64 = 32 * 1024 * 1024;
        if private_resident_bytes().is_some_and(|bytes| bytes >= WORTH_IT_BYTES) {
            // SAFETY: `malloc_trim` takes no pointers and may be called from any
            // thread.
            unsafe {
                libc::malloc_trim(0);
            }
        }
    }
}

/// Memory this process holds that is not backed by a file.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn private_resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let mut pages = statm.split_whitespace().skip(1);
    let resident: u64 = pages.next()?.parse().ok()?;
    let shared: u64 = pages.next()?.parse().ok()?;
    // SAFETY: reads a constant of the system.
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    Some(resident.saturating_sub(shared) * page)
}

#[cfg(test)]
mod tests {
    use super::*;

    // STRUCTURAL ONLY: `creation_flags` is set-only (std can't read it back), so the
    // actual CREATE_NO_WINDOW behavior is unverifiable off Windows and must be checked
    // on a Windows build. These tests only assert the helpers leave a command spawnable
    // (i.e. the spawn path can route through them without breaking).
    #[tokio::test]
    async fn tokio_helper_keeps_command_spawnable() {
        let prog = if cfg!(windows) { "cmd" } else { "true" };
        let mut cmd = tokio::process::Command::new(prog);
        if cfg!(windows) {
            cmd.args(["/C", "exit 0"]);
        }
        suppress_console_window(&mut cmd);
        let status = cmd.status().await.expect("spawn after suppress");
        assert!(status.success());
    }

    #[test]
    fn sync_helper_keeps_command_spawnable() {
        let prog = if cfg!(windows) { "cmd" } else { "true" };
        let mut cmd = std::process::Command::new(prog);
        if cfg!(windows) {
            cmd.args(["/C", "exit 0"]);
        }
        suppress_console_window_sync(&mut cmd);
        let status = cmd.status().expect("spawn after suppress");
        assert!(status.success());
    }

    #[test]
    #[cfg(unix)]
    fn normalize_utf8_locale_env_replaces_c_locale() {
        // `BTreeMap` is not imported at module scope: this test only compiles
        // on unix, so a Windows-only `cargo check` never sees it.
        use std::collections::BTreeMap;
        let mut env = BTreeMap::from([
            ("LC_ALL".to_string(), "C".to_string()),
            ("LANG".to_string(), "C".to_string()),
        ]);

        normalize_utf8_locale_env(&mut env);

        assert!(env
            .values()
            .any(|value| value.to_ascii_lowercase().contains("utf")));
    }

    #[test]
    #[cfg(unix)]
    fn normalize_utf8_locale_env_preserves_existing_utf8_locale() {
        // `BTreeMap` is not imported at module scope: this test only compiles
        // on unix, so a Windows-only `cargo check` never sees it.
        use std::collections::BTreeMap;
        let mut env = BTreeMap::from([
            ("LC_ALL".to_string(), "zh_CN.UTF-8".to_string()),
            ("LANG".to_string(), "zh_CN.UTF-8".to_string()),
        ]);

        normalize_utf8_locale_env(&mut env);

        assert_eq!(env.get("LC_ALL").map(String::as_str), Some("zh_CN.UTF-8"));
    }
}
