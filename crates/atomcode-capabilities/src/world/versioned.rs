//! Local file observations. A freshness token includes object identity so
//! replacing a file with another of the same length invalidates the observation.
use super::{FsError, PathBuf};
use serde::Serialize;
use std::io;

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct FileObservation {
    pub version: String,
    #[serde(rename = "type")]
    pub kind: EntryKind,
    pub size: u64,
}

impl FileObservation {
    fn new(meta: &std::fs::Metadata, version: String) -> Self {
        Self {
            version,
            kind: if meta.file_type().is_symlink() {
                EntryKind::Symlink
            } else if meta.is_file() {
                EntryKind::File
            } else if meta.is_dir() {
                EntryKind::Directory
            } else {
                EntryKind::Other
            },
            size: meta.len(),
        }
    }
}

#[cfg(unix)]
async fn observe(path: PathBuf, follow: bool) -> io::Result<FileObservation> {
    let meta = if follow {
        tokio::fs::metadata(path).await?
    } else {
        tokio::fs::symlink_metadata(path).await?
    };
    Ok(from_metadata(&meta))
}

#[cfg(unix)]
fn from_metadata(meta: &std::fs::Metadata) -> FileObservation {
    use std::os::unix::fs::MetadataExt;
    let version = format!(
        "{}:{}:{}:{}:{}:{}:{}",
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    );
    FileObservation::new(meta, version)
}

#[cfg(windows)]
async fn observe(path: PathBuf, follow: bool) -> io::Result<FileObservation> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };
    tokio::task::spawn_blocking(move || {
        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(
                FILE_FLAG_BACKUP_SEMANTICS
                    | if follow {
                        0
                    } else {
                        FILE_FLAG_OPEN_REPARSE_POINT
                    },
            )
            .open(path)?;
        from_open_file(&file)
    })
    .await
    .map_err(io::Error::other)?
}

#[cfg(windows)]
pub(super) fn from_open_file(file: &std::fs::File) -> io::Result<FileObservation> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO,
    };
    let handle = file.as_raw_handle();
    let mut id = BY_HANDLE_FILE_INFORMATION::default();
    let mut basic = FILE_BASIC_INFO::default();
    // Both output buffers have their declared Windows layouts; file keeps the handle alive.
    if unsafe { GetFileInformationByHandle(handle, &mut id) } == 0
        || unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&raw mut basic).cast(),
                std::mem::size_of_val(&basic) as u32,
            )
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let meta = file.metadata()?;
    let version = format!(
        "{}:{}:{}:{}:{}:{}",
        id.dwVolumeSerialNumber,
        id.nFileIndexHigh,
        id.nFileIndexLow,
        meta.len(),
        basic.LastWriteTime,
        basic.ChangeTime
    );
    Ok(FileObservation::new(&meta, version))
}

#[cfg(all(feature = "tools", unix))]
pub(super) fn from_open_file(file: &std::fs::File) -> io::Result<FileObservation> {
    Ok(from_metadata(&file.metadata()?))
}

#[cfg(not(any(unix, windows)))]
async fn observe(_: PathBuf, _: bool) -> io::Result<FileObservation> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "file versions unavailable",
    ))
}

pub(super) async fn stat(path: PathBuf, follow: bool) -> Result<Option<FileObservation>, FsError> {
    match observe(path, follow).await {
        Ok(info) => Ok(Some(info)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            Err(FsError::denied(e.to_string()))
        }
        Err(e) => Err(FsError::io(e)),
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    use crate::world::{FileSystem, LocalFs};
    use std::path::Path;

    #[cfg(unix)]
    #[tokio::test]
    async fn entry_observation_follows_parents_but_not_the_final_link() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        symlink(outside.path(), root.path().join("link")).unwrap();
        let link = world.entry_info(Path::new("link")).await.unwrap().unwrap();
        assert_eq!(link.kind, EntryKind::Symlink);
        assert!(world
            .entry_info(Path::new("link/file"))
            .await
            .unwrap_err()
            .is_denied());
        drop(outside);
        assert_eq!(
            world.entry_info(Path::new("link")).await.unwrap(),
            Some(link)
        );
        assert_eq!(world.entry_info(Path::new("absent")).await.unwrap(), None);
    }

    #[tokio::test]
    async fn file_version_changes_on_same_content_replacement_and_respects_the_world() {
        let root = tempfile::tempdir().unwrap();
        let world = LocalFs::new(root.path());
        let target = Path::new("a");
        world.write_bytes(target, b"data").await.unwrap();
        let first = world.versioned_info(target).await.unwrap().unwrap();
        assert_eq!((first.kind, first.size), (EntryKind::File, 4));
        assert_eq!(
            world.versioned_info(target).await.unwrap().unwrap().version,
            first.version
        );

        let replacement = root.path().join("replacement");
        std::fs::write(&replacement, b"data").unwrap();
        std::fs::remove_file(root.path().join(target)).unwrap();
        std::fs::rename(replacement, root.path().join(target)).unwrap();
        assert_ne!(
            world.versioned_info(target).await.unwrap().unwrap().version,
            first.version
        );
        assert_eq!(
            world
                .versioned_info(Path::new("."))
                .await
                .unwrap()
                .unwrap()
                .kind,
            EntryKind::Directory
        );
        for missing in ["absent", "a/subpath"] {
            assert_eq!(
                world.versioned_info(Path::new(missing)).await.unwrap(),
                None
            );
        }
        assert!(world
            .versioned_info(root.path().parent().unwrap())
            .await
            .unwrap_err()
            .is_denied());
    }
}
