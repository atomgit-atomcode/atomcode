//! The tracing log on disk, kept to a bounded size while processes run.
//!
//! Every atomcode process of a user appends to the same file, and some of them
//! (a WebUI service, a daemon) run for months. So the size is watched while
//! writing rather than at startup, and a process whose file another one has moved
//! aside follows to the new file instead of growing the old one unseen.
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Above this the live file is moved to a single `.old` generation, bounding
/// on-disk usage at about twice this.
const ROTATE_BYTES: u64 = 5 * 1024 * 1024;

/// How often a writer looks at the file it is writing, unless it writes
/// [`CHECK_BYTES`] sooner.
const CHECK_INTERVAL: Duration = Duration::from_secs(1);
const CHECK_BYTES: u64 = 256 * 1024;

/// The log as one process writes it. Each `write` is one whole event: the
/// subscriber hands a formatted line over in a single call, so a rotation never
/// splits one.
pub(crate) struct RotatingLog {
    path: PathBuf,
    file: File,
    limit: u64,
    interval: Duration,
    checked: Option<Instant>,
    written: u64,
}

impl RotatingLog {
    pub(crate) fn open(path: PathBuf) -> io::Result<Self> {
        Self::with_limits(path, ROTATE_BYTES, CHECK_INTERVAL)
    }

    fn with_limits(path: PathBuf, limit: u64, interval: Duration) -> io::Result<Self> {
        Ok(Self {
            file: append_to(&path)?,
            path,
            limit,
            interval,
            checked: None,
            written: 0,
        })
    }

    fn due(&self) -> bool {
        self.written >= CHECK_BYTES || self.checked.is_none_or(|at| at.elapsed() >= self.interval)
    }

    /// Follow the live file, and move it aside once it is too large. Best effort:
    /// whatever fails here, the file in hand is still written to, and the next
    /// check tries again.
    fn check(&mut self) {
        self.checked = Some(Instant::now());
        self.written = 0;
        if !self.is_live() {
            self.reopen();
        }
        let too_large = |file: &File| file.metadata().is_ok_and(|meta| meta.len() > self.limit);
        if !too_large(&self.file) {
            return;
        }
        // The lock is on the file being moved, so only its writers compete for it.
        // One that is busy means someone else is moving it now. Storage without
        // locks (Android's shared storage) still rotates.
        #[cfg(windows)]
        let Some(rotation) = RotationLock::try_acquire(&self.path, self.limit) else {
            if !self.is_live() {
                self.reopen();
            }
            return;
        };
        #[cfg(not(windows))]
        if let Err(error) = fs2::FileExt::try_lock_exclusive(&self.file) {
            if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
                return;
            }
        }
        // Whoever held the lock before may have moved the file already; moving the
        // path again would replace the history just kept with an empty log.
        let moved = !self.is_live() || std::fs::rename(&self.path, old_path(&self.path)).is_ok();
        #[cfg(windows)]
        drop(rotation);
        #[cfg(not(windows))]
        let _ = fs2::FileExt::unlock(&self.file);
        if moved {
            self.reopen();
        }
    }

    /// Whether the path still names the file in hand. Unknown counts as yes, but a
    /// path that names nothing does not: the log was deleted, and lines written to
    /// a deleted file are lost.
    fn is_live(&self) -> bool {
        let named = match same_file::Handle::from_path(&self.path) {
            Ok(named) => named,
            Err(error) => return error.kind() != io::ErrorKind::NotFound,
        };
        self.file
            .try_clone()
            .and_then(same_file::Handle::from_file)
            .map_or(true, |held| held == named)
    }

    fn reopen(&mut self) {
        if let Ok(file) = append_to(&self.path) {
            self.file = file;
        }
    }
}

// The append-only handle cannot lock on Windows. Open a reader only when
// rotating and lock just the first byte: a whole-file lock would also deny
// concurrent appends. The writer keeps its atomic append semantics.
#[cfg(windows)]
struct RotationLock(File);

#[cfg(windows)]
impl RotationLock {
    fn try_acquire(path: &Path, limit: u64) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::LockFile;

        let file = File::open(path).ok()?;
        // A peer may have rotated between the size check and this open.
        // Locking byte zero of a fresh log would block its first append.
        if file.metadata().ok()?.len() <= limit {
            return None;
        }
        // SAFETY: file owns this synchronous handle for the duration of the lock.
        if unsafe { LockFile(file.as_raw_handle(), 0, 0, 1, 0) } == 0 {
            return None;
        }
        Some(Self(file))
    }
}

#[cfg(windows)]
impl Drop for RotationLock {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::UnlockFile;

        // SAFETY: same live handle and byte range as the successful LockFile.
        unsafe { UnlockFile(self.0.as_raw_handle(), 0, 0, 1, 0) };
    }
}

impl io::Write for RotatingLog {
    fn write(&mut self, event: &[u8]) -> io::Result<usize> {
        if self.due() {
            self.check();
        }
        self.file.write_all(event)?;
        self.written = self.written.saturating_add(event.len() as u64);
        Ok(event.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn append_to(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// `atomcode.log` -> `atomcode.log.old`
fn old_path(path: &Path) -> PathBuf {
    let mut old = path.as_os_str().to_owned();
    old.push(".old");
    PathBuf::from(old)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    const LIMIT: u64 = 1000;

    fn log_in(dir: &tempfile::TempDir) -> (PathBuf, impl Fn() -> RotatingLog) {
        let path = dir.path().join("atomcode.log");
        let opened = path.clone();
        (path, move || {
            RotatingLog::with_limits(opened.clone(), LIMIT, Duration::ZERO).unwrap()
        })
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn a_process_that_never_restarts_keeps_its_log_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let (path, open) = log_in(&dir);
        let mut log = open();
        for n in 0..1000 {
            log.write_all(format!("line {n:04}\n").as_bytes()).unwrap();
        }
        let (live, old) = (read(&path), read(&old_path(&path)));
        assert!(live.len() as u64 <= LIMIT + 10, "{}", live.len());
        assert!(old.len() as u64 <= LIMIT + 10, "{}", old.len());
        let kept: Vec<_> = old.lines().chain(live.lines()).collect();
        let first = 1000 - kept.len();
        let expected: Vec<_> = (first..1000).map(|n| format!("line {n:04}")).collect();
        assert_eq!(kept, expected, "the newest lines, whole and in order");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_process_follows_when_another_one_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let (path, open) = log_in(&dir);
        let (mut service, mut terminal) = (open(), open());
        service.write_all(b"service before\n").unwrap();
        terminal.write_all(&[b'x'; LIMIT as usize]).unwrap();
        terminal.write_all(b"\nterminal after\n").unwrap();
        let kept = read(&old_path(&path));

        service.write_all(b"service after\n").unwrap();

        assert_eq!(read(&path), "\nterminal after\nservice after\n");
        assert_eq!(read(&old_path(&path)), kept, "nobody writes to the old one");
    }

    #[test]
    fn a_log_someone_else_is_moving_is_left_to_them() {
        let dir = tempfile::tempdir().unwrap();
        let (path, open) = log_in(&dir);
        let mut log = open();
        log.write_all(&[b'x'; LIMIT as usize + 1]).unwrap();
        let other = File::open(&path).unwrap();
        fs2::FileExt::lock_exclusive(&other).unwrap();
        log.check();
        assert!(!old_path(&path).exists());
        fs2::FileExt::unlock(&other).unwrap();
        log.check();
        assert_eq!(read(&old_path(&path)).len() as u64, LIMIT + 1);
        assert_eq!(read(&path), "");
    }

    #[cfg(windows)]
    #[test]
    fn a_late_rotator_leaves_the_new_log_unlocked() {
        let dir = tempfile::tempdir().unwrap();
        let (path, open) = log_in(&dir);
        let mut log = open();
        log.write_all(&[b'x'; LIMIT as usize + 1]).unwrap();
        log.check();

        assert_eq!(read(&path), "");
        assert!(RotationLock::try_acquire(&path, LIMIT).is_none());
        log.write_all(&[b'y'; LIMIT as usize]).unwrap();
        assert!(RotationLock::try_acquire(&path, LIMIT).is_none());
        assert_eq!(read(&path), "y".repeat(LIMIT as usize));
    }

    #[cfg(windows)]
    #[test]
    fn a_competing_rotation_does_not_block_appends() {
        let dir = tempfile::tempdir().unwrap();
        let (path, open) = log_in(&dir);
        let mut log = open();
        let original = "x".repeat(LIMIT as usize + 1);
        log.write_all(original.as_bytes()).unwrap();

        let guard = RotationLock::try_acquire(&path, LIMIT).unwrap();
        log.write_all(b"another writer\n").unwrap();
        assert!(!old_path(&path).exists());
        drop(guard);

        log.write_all(b"next generation\n").unwrap();
        assert_eq!(read(&old_path(&path)), original + "another writer\n");
        assert_eq!(read(&path), "next generation\n");
    }

    #[test]
    fn writers_crossing_the_limit_together_rotate_once_and_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (path, open) = log_in(&dir);
        // 8 writers, 1520 bytes in all: past the limit once, never twice.
        std::thread::scope(|threads| {
            for writer in 0..8 {
                let mut log = open();
                threads.spawn(move || {
                    for n in 0..19 {
                        log.write_all(format!("w{writer} n{n:02}--\n").as_bytes())
                            .unwrap();
                    }
                });
            }
        });
        let all = read(&old_path(&path)) + &read(&path);
        let mut lines: Vec<_> = all.lines().collect();
        lines.sort_unstable();
        let expected: Vec<_> = (0..8)
            .flat_map(|writer| (0..19).map(move |n| format!("w{writer} n{n:02}--")))
            .collect();
        assert_eq!(lines, expected);
    }

    #[test]
    fn a_deleted_log_is_started_again() {
        let dir = tempfile::tempdir().unwrap();
        let (path, open) = log_in(&dir);
        let mut log = open();
        log.write_all(b"before\n").unwrap();
        std::fs::remove_file(&path).unwrap();
        log.write_all(b"after\n").unwrap();
        assert_eq!(read(&path), "after\n");
    }
}
