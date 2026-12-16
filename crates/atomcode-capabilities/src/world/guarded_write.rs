//! Stage whole-file writes and revalidate the native target before publication.
use super::{versioned, FileObservation, FsError, FsErrorKind, LocalFs};
use std::io;
use std::path::Path;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

fn occupied(path: &Path) -> Result<bool, FsError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(FsError {
            kind: FsErrorKind::NotAFile,
            message: format!("{} is not a regular file", path.display()),
        }),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            Err(FsError::denied(e.to_string()))
        }
        Err(e) => Err(FsError::io(e)),
    }
}

fn check_target(
    world: &LocalFs,
    path: &Path,
    approved: &Path,
    cancel: &CancellationToken,
) -> Result<(), FsError> {
    if cancel.is_cancelled() {
        return Err(FsError {
            kind: FsErrorKind::Aborted,
            message: "write cancelled".into(),
        });
    }
    let resolved = world.resolve_write(path)?;
    if LocalFs::real_path(&resolved)? != approved {
        return Err(FsError {
            kind: FsErrorKind::StaleVersion,
            message: "write target changed during review".into(),
        });
    }
    Ok(())
}

/// A fully written staging entry that becomes the published file.
///
/// On Windows the staged handle must share delete: publication renames the
/// staged entry while that handle is still open, and `tempfile`'s default
/// `share_mode(0)` makes both the rename and `ReplaceFileW` fail with
/// `ERROR_SHARING_VIOLATION` (`os error 32`).
struct Staged {
    #[cfg(unix)]
    inner: tempfile::NamedTempFile,
    #[cfg(windows)]
    path: std::path::PathBuf,
    #[cfg(windows)]
    handle: Option<std::fs::File>,
    #[cfg(windows)]
    published: bool,
}

#[cfg(unix)]
impl Staged {
    fn create(dir: &Path) -> io::Result<Self> {
        tempfile::NamedTempFile::new_in(dir).map(|inner| Self { inner })
    }

    fn writer(&self) -> io::Result<std::fs::File> {
        self.inner.as_file().try_clone()
    }

    fn lock(&self) -> Result<(), std::fs::TryLockError> {
        self.inner.as_file().try_lock()
    }

    fn set_permissions(&self, permissions: std::fs::Permissions) -> io::Result<()> {
        self.inner.as_file().set_permissions(permissions)
    }

    fn publish_new(self, target: &Path) -> io::Result<std::fs::File> {
        self.inner.persist_noclobber(target).map_err(|e| e.error)
    }

    fn replace(self, target: &Path) -> io::Result<std::fs::File> {
        self.inner.persist(target).map_err(|e| e.error)
    }
}

#[cfg(windows)]
impl Staged {
    fn create(dir: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        static SEQUENCE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        loop {
            let name = format!(
                ".atomcode-stage-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let path = dir.join(name);
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(&path)
            {
                Ok(handle) => {
                    return Ok(Self {
                        path,
                        handle: Some(handle),
                        published: false,
                    })
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn writer(&self) -> io::Result<std::fs::File> {
        self.handle
            .as_ref()
            .ok_or_else(|| io::Error::other("staged handle closed before writing"))?
            .try_clone()
    }

    fn lock(&self) -> Result<(), std::fs::TryLockError> {
        match self.handle.as_ref() {
            Some(handle) => handle.try_lock(),
            None => Err(std::fs::TryLockError::Error(io::Error::other(
                "staged handle closed before locking",
            ))),
        }
    }

    fn publish_new(mut self, target: &Path) -> io::Result<std::fs::File> {
        // The staged handle shares delete, so the rename leaves it open; it
        // follows the entry to its new name and keeps the lock taken by
        // `stage` while the caller reads the returned version.
        move_file_noclobber(&self.path, target)?;
        self.published = true;
        self.handle
            .take()
            .ok_or_else(|| io::Error::other("staged handle missing at publication"))
    }

    fn replace(mut self, target: &Path) -> io::Result<std::fs::File> {
        use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
        // ReplaceFileW refuses a source with any open handle, even one that
        // shares delete, so the staged handle is closed first; the lock taken
        // in `stage` cannot cross the replacement. Version readback reopens the
        // published entry, and publication is not separated from it by an await.
        drop(self.handle.take());
        let destination = wide_path(target);
        let source = wide_path(&self.path);
        // ReplaceFileW preserves the destination security descriptor and
        // requires an existing destination. Both NUL-terminated names live
        // through the call.
        if unsafe {
            ReplaceFileW(
                destination.as_ptr(),
                source.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        self.published = true;
        std::fs::File::open(target)
    }
}

#[cfg(windows)]
impl Drop for Staged {
    fn drop(&mut self) {
        if !self.published {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(windows)]
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[cfg(windows)]
fn move_file_noclobber(source: &Path, target: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let source = wide_path(source);
    let target = wide_path(target);
    // Flags of zero mean "fail if the destination exists" — unlike `rename`,
    // which replaces. The occupied case must stay distinguishable from `publish`.
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

async fn stage(dir: &Path, bytes: &[u8]) -> Result<Staged, FsError> {
    let staging = Staged::create(dir).map_err(FsError::io)?;
    let mut writer = tokio::fs::File::from_std(staging.writer().map_err(FsError::io)?);
    writer.write_all(bytes).await.map_err(FsError::io)?;
    writer.sync_all().await.map_err(FsError::io)?;
    drop(writer);
    // Keep the successor locked across publication and receipt generation. A
    // cooperating publisher must not unlink it (changing ctime) before we read
    // the version returned to this caller. The lock follows the staged handle.
    staging.lock().map_err(FsError::io)?;
    Ok(staging)
}

pub(super) async fn publish(
    world: &LocalFs,
    path: &Path,
    approved: &Path,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<Option<FileObservation>, FsError> {
    check_target(world, path, approved, cancel)?;
    if occupied(approved)? {
        return Ok(None);
    }
    let dir = approved
        .parent()
        .ok_or_else(|| FsError::not_a_file(approved))?;
    tokio::fs::create_dir_all(dir).await.map_err(FsError::io)?;
    check_target(world, path, approved, cancel)?;
    let staging = stage(dir, bytes).await?;
    check_target(world, path, approved, cancel)?;
    // No await separates the final check and publication. Dropping the future
    // while staging only removes the temporary name.
    let file = match staging.publish_new(approved) {
        Ok(file) => file,
        Err(error) => {
            if occupied(approved)? || error.kind() == io::ErrorKind::AlreadyExists {
                return Ok(None);
            }
            return Err(FsError::io(error));
        }
    };
    versioned::from_open_file(&file).map(Some).map_err(|e| {
        FsError::io(format!(
            "file published but its version is unconfirmed: {e}"
        ))
    })
}

fn stale() -> FsError {
    FsError {
        kind: FsErrorKind::StaleVersion,
        message: "file changed since it was observed".into(),
    }
}

fn open_original(approved: &Path) -> Result<std::fs::File, FsError> {
    let open = |write: bool| {
        let mut options = std::fs::OpenOptions::new();
        options.read(!write).write(write);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        options.open(approved)
    };
    open(false)
        .or_else(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                open(true)
            } else {
                Err(error)
            }
        })
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                stale()
            } else {
                FsError::io(e)
            }
        })
}

async fn lock_original(
    original: &std::fs::File,
    world: &LocalFs,
    path: &Path,
    approved: &Path,
    cancel: &CancellationToken,
) -> Result<(), FsError> {
    // Other bridge processes lock the same observed inode. After waiting we
    // revalidate the path as well as the open handle; it may now name a successor.
    loop {
        check_target(world, path, approved, cancel)?;
        match original.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => tokio::select! {
                _ = cancel.cancelled() => continue,
                _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
            },
            Err(std::fs::TryLockError::Error(e)) => return Err(FsError::io(e)),
        }
    }
    Ok(())
}

pub(super) async fn delete(
    world: &LocalFs,
    path: &Path,
    approved: &Path,
    expected: Option<&str>,
    cancel: &CancellationToken,
) -> Result<String, FsError> {
    loop {
        check_target(world, path, approved, cancel)?;
        let info = versioned::stat(approved.to_owned(), false)
            .await?
            .ok_or_else(stale)?;
        if info.kind != super::EntryKind::File {
            return Err(FsError {
                kind: FsErrorKind::NotAFile,
                message: format!("{} is not a regular file", approved.display()),
            });
        }
        if expected.is_some_and(|version| version != info.version) {
            return Err(stale());
        }
        let original = open_original(approved)?;
        lock_original(&original, world, path, approved, cancel).await?;
        let locked = versioned::from_open_file(&original).map_err(FsError::io)?;
        let named = versioned::stat(approved.to_owned(), false).await?;
        if locked != info || named.as_ref() != Some(&info) {
            if expected.is_some() {
                return Err(stale());
            }
            continue;
        }
        check_target(world, path, approved, cancel)?;
        std::fs::remove_file(approved).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                stale()
            } else {
                FsError::io(e)
            }
        })?;
        return Ok(info.version);
    }
}

pub(super) async fn replace(
    world: &LocalFs,
    path: &Path,
    approved: &Path,
    version: &str,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<FileObservation, FsError> {
    check_target(world, path, approved, cancel)?;
    let expected = || async {
        match versioned::stat(approved.to_owned(), false).await? {
            Some(info) if info.kind != super::EntryKind::File => Err(FsError {
                kind: FsErrorKind::NotAFile,
                message: "destination is not a regular file".into(),
            }),
            Some(info) if info.version == version => Ok(()),
            _ => Err(stale()),
        }
    };
    expected().await?;
    let original = open_original(approved)?;
    let staging = stage(approved.parent().ok_or_else(stale)?, bytes).await?;
    lock_original(&original, world, path, approved, cancel).await?;
    if versioned::from_open_file(&original)
        .map_err(FsError::io)?
        .version
        != version
    {
        return Err(stale());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = original
            .metadata()
            .map_err(FsError::io)?
            .permissions()
            .mode()
            & 0o777;
        staging
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(FsError::io)?;
    }
    expected().await?;
    check_target(world, path, approved, cancel)?;
    let file = staging.replace(approved).map_err(FsError::io)?;
    versioned::from_open_file(&file)
        .map_err(|e| FsError::io(format!("file replaced but its version is unconfirmed: {e}")))
}

pub(super) async fn move_file(
    world: &LocalFs,
    source: super::ReviewedPath<'_>,
    version: &str,
    destination: super::ReviewedPath<'_>,
    intent: super::MoveDestination<'_>,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<super::MoveReceipt, FsError> {
    use super::{EntryKind, MoveDestination, MoveReceipt};
    let check_paths = || {
        check_target(world, source.path, source.canonical, cancel)?;
        check_target(world, destination.path, destination.canonical, cancel)
    };
    let same = || FsError {
        kind: FsErrorKind::SameTarget,
        message: "source and destination identify the same file".into(),
    };
    let occupied = || FsError {
        kind: FsErrorKind::AlreadyExists,
        message: "move destination already exists".into(),
    };
    check_paths()?;
    if source.canonical == destination.canonical {
        return Err(same());
    }
    let source_info = versioned::stat(source.canonical.to_owned(), false)
        .await?
        .ok_or_else(stale)?;
    if source_info.kind != EntryKind::File {
        return Err(FsError::not_a_file(source.canonical));
    }
    if source_info.version != version {
        return Err(stale());
    }
    let original = open_original(source.canonical)?;
    let dir = destination.canonical.parent().ok_or_else(stale)?;
    loop {
        check_paths()?;
        if versioned::from_open_file(&original).map_err(FsError::io)? != source_info
            || versioned::stat(source.canonical.to_owned(), false)
                .await?
                .as_ref()
                != Some(&source_info)
        {
            return Err(stale());
        }
        let prior = versioned::stat(destination.canonical.to_owned(), false).await?;
        if let Some(info) = &prior {
            if info.kind != EntryKind::File {
                return Err(FsError::not_a_file(destination.canonical));
            }
            if info.version == version {
                return Err(same());
            }
        }
        match intent {
            MoveDestination::Create if prior.is_some() => return Err(occupied()),
            MoveDestination::Replace(v)
                if prior.as_ref().map(|i| i.version.as_str()) != Some(v) =>
            {
                return Err(stale())
            }
            _ => {}
        }
        let previous = if prior.is_some() {
            match open_original(destination.canonical) {
                Ok(file) => Some(file),
                Err(e)
                    if e.kind == FsErrorKind::StaleVersion
                        && matches!(intent, MoveDestination::Overwrite) =>
                {
                    continue
                }
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        // Release the entire pair on contention, including when two aliases
        // of the same inode have different lexical order in another process.
        let mut pair = vec![(source.canonical, &original)];
        if let Some(file) = &previous {
            pair.push((destination.canonical, file));
        }
        pair.sort_by_key(|(path, _)| *path);
        let mut locks = Vec::new();
        for (_, file) in &pair {
            match file.try_lock() {
                Ok(()) => locks.push(HeldLock(file)),
                Err(std::fs::TryLockError::WouldBlock) => break,
                Err(std::fs::TryLockError::Error(e)) => return Err(FsError::io(e)),
            }
        }
        if locks.len() != pair.len() {
            drop(locks);
            tokio::select! {
                _ = cancel.cancelled() => {},
                _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
            }
            continue;
        }
        if versioned::from_open_file(&original).map_err(FsError::io)? != source_info
            || versioned::stat(source.canonical.to_owned(), false)
                .await?
                .as_ref()
                != Some(&source_info)
        {
            return Err(stale());
        }
        if versioned::stat(destination.canonical.to_owned(), false).await? != prior
            || previous
                .as_ref()
                .map(versioned::from_open_file)
                .transpose()
                .map_err(FsError::io)?
                != prior
        {
            continue;
        }
        check_paths()?;
        tokio::fs::create_dir_all(dir).await.map_err(FsError::io)?;
        check_paths()?;
        let staging = stage(dir, bytes).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = original
                .metadata()
                .map_err(FsError::io)?
                .permissions()
                .mode()
                & 0o777;
            staging
                .set_permissions(std::fs::Permissions::from_mode(mode))
                .map_err(FsError::io)?;
        }
        if versioned::stat(source.canonical.to_owned(), false)
            .await?
            .as_ref()
            != Some(&source_info)
        {
            return Err(stale());
        }
        if versioned::stat(destination.canonical.to_owned(), false).await? != prior {
            continue;
        }
        check_paths()?;
        let file = if prior.is_some() {
            staging
                .replace(destination.canonical)
                .map_err(FsError::io)?
        } else {
            match staging.publish_new(destination.canonical) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(FsError::io(e)),
            }
        };
        // No await or cancellation point after destination publication.
        let destination_info = versioned::from_open_file(&file).map_err(|e| {
            FsError::io(format!(
                "move destination published; version unconfirmed: {e}"
            ))
        })?;
        let remove_source = || {
            if LocalFs::real_path(&world.resolve_write(source.path)?)? != source.canonical
                || versioned::from_open_file(&open_original(source.canonical)?)
                    .map_err(FsError::io)?
                    != source_info
            {
                return Err(stale());
            }
            std::fs::remove_file(source.canonical).map_err(|e| match e.kind() {
                io::ErrorKind::PermissionDenied => FsError::denied(e.to_string()),
                io::ErrorKind::NotFound => stale(),
                _ => FsError::io(e),
            })
        };
        return Ok(MoveReceipt {
            destination: destination_info,
            previous_destination: prior.map(|i| i.version),
            source_failure: remove_source().err(),
        });
    }
}

struct HeldLock<'a>(&'a std::fs::File);
impl Drop for HeldLock<'_> {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Retry only races detected before publication. A failure after publication
/// is uncertain and must reach the caller without a second write.
pub(super) async fn upsert(
    world: &LocalFs,
    path: &Path,
    approved: &Path,
    bytes: &[u8],
    cancel: &CancellationToken,
) -> Result<(FileObservation, Option<String>), FsError> {
    loop {
        check_target(world, path, approved, cancel)?;
        match versioned::stat(approved.to_owned(), false).await? {
            Some(old) => match replace(world, path, approved, &old.version, bytes, cancel).await {
                Ok(new) => return Ok((new, Some(old.version))),
                Err(e) if e.kind == FsErrorKind::StaleVersion => continue,
                Err(e) => return Err(e),
            },
            None => {
                if let Some(new) = publish(world, path, approved, bytes, cancel).await? {
                    return Ok((new, None));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::FileSystem;

    #[tokio::test]
    async fn move_guards_both_names_and_returns_the_actual_destination_version() {
        use crate::world::{MoveDestination::*, ReviewedPath};
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let a = root.path().join("source");
        let b = root.path().join("destination");
        std::fs::write(&a, b"source").unwrap();
        std::fs::write(&b, b"previous").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o750)).unwrap();
        }
        let ac = world.canonicalize(&a).await.unwrap();
        let bc = world.canonicalize(&b).await.unwrap();
        let source = ReviewedPath {
            path: &a,
            canonical: &ac,
        };
        let dest = ReviewedPath {
            path: &b,
            canonical: &bc,
        };
        let version = world.versioned_info(&a).await.unwrap().unwrap().version;
        let old = world.versioned_info(&b).await.unwrap().unwrap().version;
        let token = CancellationToken::new();
        assert_eq!(
            world
                .move_file(source, &version, source, Overwrite, b"same", &token)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::SameTarget
        );
        assert_eq!(
            world
                .move_file(source, &version, dest, Create, b"collision", &token)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::AlreadyExists
        );
        assert_eq!(
            world
                .move_file(source, "obsolete", dest, Overwrite, b"stale", &token)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::StaleVersion
        );
        assert_eq!(
            world
                .move_file(
                    source,
                    &version,
                    dest,
                    Replace("obsolete"),
                    b"stale",
                    &token
                )
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::StaleVersion
        );
        assert_eq!(std::fs::read(&b).unwrap(), b"previous");
        let receipt = world
            .move_file(source, &version, dest, Replace(&old), b"edited", &token)
            .await
            .unwrap();
        assert_eq!(receipt.source_failure, None);
        assert_eq!(receipt.previous_destination, Some(old));
        assert_eq!(
            world.versioned_info(&b).await.unwrap(),
            Some(receipt.destination)
        );
        assert_eq!(std::fs::read(&b).unwrap(), b"edited");
        assert!(!a.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&b).unwrap().permissions().mode() & 0o777,
                0o750
            );
        }
    }

    #[tokio::test]
    async fn opposite_moves_consume_one_pair_of_versions() {
        use crate::world::{MoveDestination, ReviewedPath};
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let a = root.path().join("a");
        let b = root.path().join("b");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let ac = world.canonicalize(&a).await.unwrap();
        let bc = world.canonicalize(&b).await.unwrap();
        let first = ReviewedPath {
            path: &a,
            canonical: &ac,
        };
        let second = ReviewedPath {
            path: &b,
            canonical: &bc,
        };
        let av = world.versioned_info(&a).await.unwrap().unwrap().version;
        let bv = world.versioned_info(&b).await.unwrap().unwrap().version;
        let cancel = CancellationToken::new();
        let (ab, ba) = tokio::join!(
            world.move_file(
                first,
                &av,
                second,
                MoveDestination::Replace(&bv),
                b"a",
                &cancel
            ),
            world.move_file(
                second,
                &bv,
                first,
                MoveDestination::Replace(&av),
                b"b",
                &cancel
            )
        );
        let (winner, error, kept, removed, bytes) = match (ab, ba) {
            (Ok(moved), Err(e)) => (moved, e, b, a, b"a"),
            (Err(e), Ok(moved)) => (moved, e, a, b, b"b"),
            outcomes => panic!("expected one move to win: {outcomes:?}"),
        };
        assert!(winner.source_failure.is_none());
        assert_eq!(error.kind, FsErrorKind::StaleVersion);
        assert_eq!(std::fs::read(kept).unwrap(), bytes);
        assert!(!removed.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn move_reports_a_published_destination_when_the_source_directory_prevents_unlink() {
        use crate::world::{MoveDestination, ReviewedPath};
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let locked = root.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        let a = locked.join("a");
        let b = root.path().join("b");
        std::fs::write(&a, b"source").unwrap();
        let ac = world.canonicalize(&a).await.unwrap();
        let bc = world.canonicalize(&b).await.unwrap();
        let version = world.versioned_info(&a).await.unwrap().unwrap().version;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let may_remove = std::fs::write(locked.join("probe"), b"").is_ok();
        let receipt = world
            .move_file(
                ReviewedPath {
                    path: &a,
                    canonical: &ac,
                },
                &version,
                ReviewedPath {
                    path: &b,
                    canonical: &bc,
                },
                MoveDestination::Create,
                b"source",
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(receipt.previous_destination, None);
        assert_eq!(std::fs::read(&b).unwrap(), b"source");
        assert_eq!(receipt.source_failure.is_some(), !may_remove);
        assert_eq!(a.exists(), !may_remove);
    }

    #[tokio::test]
    async fn concurrent_unconditional_writes_report_the_predecessor_they_replaced() {
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let path = root.path().join("nested/note");
        let approved = world.canonicalize(&path).await.unwrap();
        let cancel = CancellationToken::new();
        let (first, second) = tokio::join!(
            world.publish_bytes(&path, &approved, b"first", &cancel),
            world.publish_bytes(&path, &approved, b"second", &cancel)
        );
        let (first, second) = (first.unwrap(), second.unwrap());
        let (created, updated, last) = if first.1.is_none() {
            (first, second, "second")
        } else {
            (second, first, "first")
        };
        assert!(created.1.is_none());
        assert_eq!(updated.1, Some(created.0.version));
        assert_eq!(world.versioned_info(&path).await.unwrap(), Some(updated.0));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), last);
    }

    #[tokio::test]
    async fn deletion_and_replacement_cannot_consume_the_same_file_version() {
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let path = root.path().join("note");
        std::fs::write(&path, b"original").unwrap();
        let approved = world.canonicalize(&path).await.unwrap();
        let initial = world.versioned_info(&path).await.unwrap().unwrap().version;
        let cancel = CancellationToken::new();
        let (removed, replaced) = tokio::join!(
            world.delete_file(&path, &approved, Some(&initial), &cancel),
            world.replace_bytes_if_version(&path, &approved, &initial, b"successor", &cancel)
        );
        match (removed, replaced) {
            (Ok(version), Err(error)) => {
                assert_eq!(version, initial);
                assert_eq!(error.kind, FsErrorKind::StaleVersion);
                assert!(!path.exists());
            }
            (Err(error), Ok(_)) => {
                assert_eq!(error.kind, FsErrorKind::StaleVersion);
                assert_eq!(std::fs::read(&path).unwrap(), b"successor");
            }
            result => panic!("expected exactly one mutation: {result:?}"),
        }
    }

    #[tokio::test]
    async fn delete_checks_the_target_version_and_cancellation_before_unlinking() {
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let path = root.path().join("note");
        let approved = world.canonicalize(&path).await.unwrap();
        let cancel = CancellationToken::new();
        assert_eq!(
            world
                .delete_file(&path, &approved, None, &cancel)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::StaleVersion
        );
        std::fs::write(&path, b"old").unwrap();
        let old = world.versioned_info(&path).await.unwrap().unwrap().version;
        std::fs::write(&path, b"current").unwrap();
        assert_eq!(
            world
                .delete_file(&path, &approved, Some(&old), &cancel)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::StaleVersion
        );
        let stopped = cancel.child_token();
        stopped.cancel();
        assert_eq!(
            world
                .delete_file(&path, &approved, None, &stopped)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::Aborted
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"current");
        let current = world.versioned_info(&path).await.unwrap().unwrap().version;
        assert_eq!(
            world
                .delete_file(&path, &approved, None, &cancel)
                .await
                .unwrap(),
            current
        );
        assert!(!path.exists());
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            world
                .delete_file(&path, &approved, None, &cancel)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::NotAFile
        );
        assert!(path.is_dir());
    }

    #[tokio::test]
    async fn only_one_replacement_can_consume_an_observed_version() {
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let path = root.path().join("test");
        std::fs::write(&path, b"old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
        }
        let approved = world.canonicalize(&path).await.unwrap();
        let version = world.versioned_info(&path).await.unwrap().unwrap().version;
        let cancel = CancellationToken::new();
        let (a, b) = tokio::join!(
            world.replace_bytes_if_version(&path, &approved, &version, b"first", &cancel),
            world.replace_bytes_if_version(&path, &approved, &version, b"second", &cancel)
        );
        let (winner, error, expected) = match (a, b) {
            (Ok(info), Err(e)) => (info, e, "first"),
            (Err(e), Ok(info)) => (info, e, "second"),
            result => panic!("expected one winner: {result:?}"),
        };
        assert_eq!(error.kind, FsErrorKind::StaleVersion);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(world.versioned_info(&path).await.unwrap(), Some(winner));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o750
            );
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            world
                .replace_bytes_if_version(&path, &approved, &version, b"late", &cancel)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::StaleVersion
        );
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn guarded_creation_rechecks_the_world_target_and_cancellation() {
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let path = root.path().join("new");
        let approved = world.canonicalize(&path).await.unwrap();
        let token = CancellationToken::new();
        assert!(LocalFs::read_only(root.path())
            .create_bytes_if_absent(&path, &approved, b"data", &token)
            .await
            .unwrap_err()
            .is_denied());
        assert_eq!(
            world
                .create_bytes_if_absent(&path, &approved.with_extension("other"), b"data", &token)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::StaleVersion
        );
        token.cancel();
        assert_eq!(
            world
                .create_bytes_if_absent(&path, &approved, b"data", &token)
                .await
                .unwrap_err()
                .kind,
            FsErrorKind::Aborted
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);

        let token = CancellationToken::new();
        let (a, b) = tokio::join!(
            world.create_bytes_if_absent(&path, &approved, b"a", &token),
            world.create_bytes_if_absent(&path, &approved, b"b", &token)
        );
        let a = a.unwrap();
        let b = b.unwrap();
        assert_ne!(a.is_some(), b.is_some());
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes, if a.is_some() { b"a" } else { b"b" });
        assert_eq!(a.or(b), world.versioned_info(&path).await.unwrap());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }
}
