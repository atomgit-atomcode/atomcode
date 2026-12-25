//! Publish machine-local files without replacing an existing entry.
use std::io::{self, Write};
use std::path::Path;

pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => Ok(()),
        // Darwin reports ENOTSUP (45) as Uncategorized. Do not retry permission,
        // disk-full or ordinary AlreadyExists errors through a weaker operation.
        #[cfg(target_os = "macos")]
        Err(e) if e.error.raw_os_error() == Some(libc::ENOTSUP) => {
            drop(e.file);
            create_exclusive(path, |file| file.write_all(bytes))
        }
        Err(e) => Err(e.error),
    }
}

// macOS exFAT supports neither RENAME_EXCL nor hard links. Serialize our
// readers and writers on the containing directory, without leaving lock files.
// O_EXCL still protects against writers that don't participate in this lock.
#[cfg(target_os = "macos")]
fn open_dir(dir: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(dir)
}

#[cfg(target_os = "macos")]
pub(crate) fn read_guard(dir: &Path) -> io::Result<Option<std::fs::File>> {
    let guard = open_dir(dir)?;
    match guard.lock_shared() {
        Ok(()) => Ok(Some(guard)),
        // Volumes without directory locks can still use atomic publication.
        // The exclusive-create fallback below always requires a working lock.
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTSUP | libc::EOPNOTSUPP)) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(target_os = "macos")]
fn create_exclusive(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    use std::fs::{self, File};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let guard = open_dir(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    guard.lock()?;
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let result = write(&mut file).and_then(|()| file.sync_all());
    // Avoid reporting success or deleting a replacement if the name changed.
    let created = file.metadata()?;
    let current = fs::symlink_metadata(path)?;
    if (created.dev(), created.ino()) != (current.dev(), current.ino()) {
        return Err(io::Error::other("file replaced during exclusive creation"));
    }
    if result.is_err() {
        fs::remove_file(path)?;
    }
    result
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn no_clobber_fallback_respects_existing_files_and_cleans_up_after_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        let failure = create_exclusive(&path, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("write failed"))
        });
        assert_eq!(failure.unwrap_err().to_string(), "write failed");
        assert!(!path.exists());
        create_exclusive(&path, |file| file.write_all(b"original")).unwrap();
        let conflict = create_exclusive(&path, |_| panic!("must not write"));
        assert_eq!(conflict.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"original");
    }

    #[test]
    fn no_clobber_detects_and_preserves_a_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        let result = create_exclusive(&path, |_| {
            fs::rename(&path, dir.path().join("moved"))?;
            fs::write(&path, b"replacement")?;
            Ok(())
        });
        assert!(result.unwrap_err().to_string().contains("replaced"));
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
    }
}
