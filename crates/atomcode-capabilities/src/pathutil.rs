//! Path helpers shared by the `tools` and `codeintel` tool families. Kept OUTSIDE
//! `tools/` and free of any feature `cfg` because `codeintel` is deliberately
//! independent of the `tools` feature (see `codeintel/mod.rs`) yet must resolve
//! model-supplied paths the SAME way — including leading-`~` expansion, so
//! `read_file("~/x")` and `read_symbol("~/x")` and `glob("~/x/**")` agree with the
//! shell (which the `bash` tool relies on).
// Every helper here has a caller under `tools`; a build without it (only
// `codeintel`, or no features at all) uses a subset, and that is expected.
#![cfg_attr(not(feature = "tools"), allow(dead_code))]

use std::path::{Path, PathBuf};

/// Directories never descended into during a walk (build artifacts / VCS / caches /
/// temp). Shared by the `tools` walkers (grep/glob/list/search_replace) AND the
/// `codeintel` index walk — one list so they can never drift. Lives here (ungated)
/// rather than in `tools/` because `codeintel` is independent of the `tools` feature.
pub(crate) const SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "__pycache__",
    ".next",
    "dist",
    "build",
    ".cache",
    "vendor",
    ".venv",
    "venv",
    ".idea",
    ".vscode",
    "datalog",
    "logs",
    "log",
    ".claude",
    "runs",
    "tmp",
    "temp",
];

/// Should a directory with this name be skipped during a walk? `AppData` is matched
/// case-insensitively — on Windows a huge `C:/Users/<name>` workdir buries the tree
/// under `AppData\Local\Temp` (issue #1538), and it is never project source.
///
/// The fixed list only. Our own per-project dir (plugin clones, tool-output
/// artifacts, team worktrees — whole copies of the repository) is skipped too,
/// but its name is the host's: see [`skip_dir_for`].
pub(crate) fn is_skip_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name) || name.starts_with(".venv-") || name.eq_ignore_ascii_case("appdata")
}

/// The skip test for a walk in a product whose per-project dir is named
/// `dirs.project_dir_name()`: the fixed list plus that dir.
pub(crate) fn skip_dir_for(dirs: &crate::ProductDirs) -> crate::world::SkipDir {
    let own: std::sync::Arc<str> = dirs.project_dir_name().into();
    std::sync::Arc::new(move |name: &str| is_skip_dir(name) || name == &*own)
}

/// The user's home directory, dependency-free (`HOME`, or `USERPROFILE` on Windows).
pub(crate) fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let var = std::env::var_os("USERPROFILE");
    #[cfg(not(windows))]
    let var = std::env::var_os("HOME");
    var.map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

/// Expand a leading `~`/`~/` (and, on Windows, `~\`) against `home`; returns `None`
/// when `raw` is not a home-relative tilde form so the caller's absolute/relative
/// handling runs unchanged. Deliberately does NOT expand `~user/…` (needs a passwd
/// lookup), Windows 8.3 short names (`PROGRA~1`), or Office temp/lock files
/// (`~$doc.docx`).
pub(crate) fn expand_tilde_with_home(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    let rest = tilde_rest(raw)?;
    let home = home?;
    if rest.is_empty() {
        return Some(home.to_path_buf());
    }
    // `Path::join` REPLACES the whole path when its argument is absolute, so a `rest`
    // beginning with a separator (`~//etc` → rest `/etc`) would escape home entirely.
    // Strip leading separators so `rest` is ALWAYS joined as home-relative (the shell
    // keeps `~//etc` under `$HOME` too).
    let rest = rest.trim_start_matches(|c| c == '/' || (cfg!(windows) && c == '\\'));
    Some(home.join(rest))
}

/// [`expand_tilde_with_home`] using the process home. Checks the (cheap, alloc-free)
/// tilde shape BEFORE reading the environment, so a non-tilde path pays no env read.
pub(crate) fn expand_tilde(raw: &str) -> Option<PathBuf> {
    tilde_rest(raw)?; // fast-path: skip the env read entirely unless there's a `~`
    expand_tilde_with_home(raw, home_dir().as_deref())
}

/// The part of `raw` AFTER a leading `~` separator (empty for a bare `~`), or `None`
/// if `raw` is not a home-relative tilde form. Matches only `~`, `~/…`, and — on
/// Windows, where `\` is a separator — `~\…`.
fn tilde_rest(raw: &str) -> Option<&str> {
    if raw == "~" {
        return Some("");
    }
    raw.strip_prefix("~/").or_else(|| {
        if cfg!(windows) {
            raw.strip_prefix(r"~\")
        } else {
            None
        }
    })
}

/// The user's real home directory, resolving `SUDO_USER` first (so `atomcode`
/// launched under `sudo` still finds the invoking user's home, not root's).
/// Falls back to `dirs::home_dir()`. Ported from `core::tool::real_home_dir`
/// for the `plugin` feature (installer `~` expansion).
#[cfg(feature = "plugin")]
pub fn real_home_dir() -> Option<PathBuf> {
    if let Ok(sudo_user) = std::env::var("SUDO_USER") {
        if let Some(home) = get_user_home(&sudo_user) {
            return Some(home);
        }
    }
    dirs::home_dir()
}

/// Look up a user's home via `getpwnam_r` (Unix). Returns `None` off-Unix.
#[cfg(all(feature = "plugin", unix))]
fn get_user_home(username: &str) -> Option<PathBuf> {
    use std::ffi::CString;
    use std::ptr;

    let username_c = CString::new(username).ok()?;
    // SAFETY: getpwnam_r is the thread-safe passwd lookup; buffers are sized and owned here.
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut buf = vec![0u8; 4096];
        let mut result: *mut libc::passwd = ptr::null_mut();
        let ret = libc::getpwnam_r(
            username_c.as_ptr(),
            &mut pwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        );
        if ret == 0 && !result.is_null() {
            let home = std::ffi::CStr::from_ptr(pwd.pw_dir)
                .to_string_lossy()
                .into_owned();
            return Some(PathBuf::from(home));
        }
    }
    None
}

#[cfg(all(feature = "plugin", not(unix)))]
fn get_user_home(_username: &str) -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_leading_tilde_to_home() {
        let home = Path::new("/Users/csdn");
        assert_eq!(
            expand_tilde_with_home("~/.atomcode/x", Some(home)),
            Some(PathBuf::from("/Users/csdn/.atomcode/x"))
        );
        // A bare `~` (and `~/`) is the home dir itself.
        assert_eq!(
            expand_tilde_with_home("~", Some(home)),
            Some(PathBuf::from("/Users/csdn"))
        );
        assert_eq!(
            expand_tilde_with_home("~/", Some(home)),
            Some(PathBuf::from("/Users/csdn"))
        );
    }

    #[test]
    fn tilde_rest_with_leading_separators_stays_under_home() {
        // `Path::join` REPLACES on an absolute arg, so a `rest` beginning with a
        // separator (`~//etc/passwd` → rest `/etc/passwd`) must NOT escape home.
        let home = Path::new("/Users/csdn");
        assert_eq!(
            expand_tilde_with_home("~//etc/passwd", Some(home)),
            Some(PathBuf::from("/Users/csdn/etc/passwd"))
        );
        assert_eq!(
            expand_tilde_with_home("~//", Some(home)),
            Some(PathBuf::from("/Users/csdn"))
        );
    }

    #[test]
    fn non_home_forms_are_not_expanded() {
        let home = Path::new("/Users/csdn");
        // `~user/…`, 8.3 short names, Office temp files: not home-relative.
        assert_eq!(expand_tilde_with_home("~bob/notes.txt", Some(home)), None);
        assert_eq!(expand_tilde_with_home("PROGRA~1", Some(home)), None);
        assert_eq!(expand_tilde_with_home("~$report.docx", Some(home)), None);
        // Ordinary relative / absolute paths are not tilde forms.
        assert_eq!(expand_tilde_with_home("src/main.rs", Some(home)), None);
        assert_eq!(expand_tilde_with_home("/etc/hosts", Some(home)), None);
    }

    #[test]
    fn no_home_declines_expansion() {
        // No resolvable home → decline, so the caller degrades to its relative-join.
        assert_eq!(expand_tilde_with_home("~/.atomcode/x", None), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn backslash_is_literal_on_unix() {
        // On Unix `\` is an ordinary filename char, so `~\foo` is not a tilde form.
        assert_eq!(
            expand_tilde_with_home(r"~\foo", Some(Path::new("/Users/csdn"))),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn backslash_expands_on_windows() {
        let home = Path::new(r"C:\Users\csdn");
        assert_eq!(
            expand_tilde_with_home(r"~\.atomcode\x", Some(home)),
            Some(PathBuf::from(r"C:\Users\csdn\.atomcode\x"))
        );
        // Doubled separator must not escape to the drive root.
        assert_eq!(
            expand_tilde_with_home(r"~\\Windows", Some(home)),
            Some(PathBuf::from(r"C:\Users\csdn\Windows"))
        );
    }

    #[cfg(feature = "plugin")]
    #[test]
    fn real_home_dir_without_sudo_matches_dirs_home() {
        // In the normal (non-sudo) test process there is no SUDO_USER, so real_home_dir
        // must equal dirs::home_dir(). (We do not mutate SUDO_USER — env is process-global
        // and would race other tests.)
        if std::env::var("SUDO_USER").is_err() {
            assert_eq!(super::real_home_dir(), dirs::home_dir());
        }
    }
}

/// Explicitly expanding ignored content includes build/dependency directories,
/// but never VCS metadata or the product's internal clones/artifacts.
pub(crate) fn search_skip_dir_for(
    dirs: &crate::ProductDirs,
    respect_gitignore: bool,
) -> crate::world::SkipDir {
    if respect_gitignore {
        return skip_dir_for(dirs);
    }
    let own: std::sync::Arc<str> = dirs.project_dir_name().into();
    std::sync::Arc::new(move |name| matches!(name, ".git" | ".hg" | ".svn") || name == &*own)
}
