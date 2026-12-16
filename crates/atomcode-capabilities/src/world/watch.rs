//! Native invalidations contain no file contents or neighbouring path names.
use super::{FileSystem, FileWatch, FsError, FsErrorKind, LocalFs, ReviewedPath};
use fs_notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use tokio::sync::watch;

struct Subscription {
    _watcher: RecommendedWatcher,
    events: watch::Receiver<Result<(), FsError>>,
    world: LocalFs,
    path: PathBuf,
    canonical: PathBuf,
}

impl Subscription {
    async fn validate(&self) -> Result<(), FsError> {
        if self.world.canonicalize(&self.path).await? != self.canonical {
            return Err(FsError {
                kind: FsErrorKind::StaleVersion,
                message: "filesystem watch target changed".into(),
            });
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl FileWatch for Subscription {
    async fn changed(&mut self) -> Result<(), FsError> {
        self.events
            .changed()
            .await
            .map_err(|_| FsError::io("filesystem watcher closed"))?;
        self.events.borrow_and_update().clone()?;
        self.validate().await
    }
}

fn invalidates(event: &Event, target: &Path, directory: bool) -> bool {
    event.need_rescan()
        || (!matches!(event.kind, EventKind::Access(_))
            && event
                .paths
                .iter()
                .any(|p| p == target || (directory && p.parent() == Some(target))))
}

pub(super) async fn subscribe(
    world: &LocalFs,
    target: ReviewedPath<'_>,
) -> Result<Box<dyn FileWatch>, FsError> {
    let path = target.path.to_owned();
    let canonical = world.canonicalize(&path).await?;
    if canonical != target.canonical {
        return Err(FsError {
            kind: FsErrorKind::StaleVersion,
            message: "filesystem watch target changed".into(),
        });
    }
    let watched = canonical.clone();
    let (tx, events) = watch::channel(Ok(()));
    let watcher = tokio::task::spawn_blocking(move || {
        let directory = match std::fs::metadata(&watched) {
            Ok(meta) => meta.is_dir(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(FsError::io(e)),
        };
        let root = if directory {
            watched.as_path()
        } else {
            watched
                .parent()
                .ok_or_else(|| FsError::io("watch target has no parent"))?
        };
        let filter = watched.clone();
        let mut watcher = RecommendedWatcher::new(
            move |event: fs_notify::Result<Event>| {
                let change = match event {
                    Ok(event) if invalidates(&event, &filter, directory) => Ok(()),
                    Ok(_) => return,
                    Err(_) => Err(FsError::io("filesystem watcher failed")),
                };
                tx.send_if_modified(|previous| {
                    if previous.is_err() {
                        return false;
                    }
                    *previous = change;
                    true
                });
            },
            Config::default().with_follow_symlinks(false),
        )
        .map_err(FsError::io)?;
        watcher
            .watch(root, RecursiveMode::NonRecursive)
            .map_err(FsError::io)?;
        Ok(watcher)
    })
    .await
    .map_err(FsError::io)??;
    let sub = Subscription {
        _watcher: watcher,
        events,
        world: world.clone(),
        path,
        canonical,
    };
    sub.validate().await?;
    Ok(Box::new(sub))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs_notify::event::{AccessKind, ModifyKind};

    #[test]
    fn invalidations_exclude_neighbours_descendants_and_read_access() {
        let target = Path::new("/root/folder");
        let event = |p: &str| Event::new(EventKind::Modify(ModifyKind::Any)).add_path(p.into());
        assert!(invalidates(&event("/root/folder"), target, false));
        assert!(!invalidates(&event("/root/neighbour"), target, false));
        assert!(!invalidates(&event("/root/folder/file"), target, false));
        assert!(invalidates(&event("/root/folder/file"), target, true));
        assert!(!invalidates(&event("/root/folder/sub/file"), target, true));
        let read = Event::new(EventKind::Access(AccessKind::Read)).add_path(target.into());
        assert!(!invalidates(&read, target, false));
    }

    // Uses real time because both notifications originate outside Tokio.
    #[tokio::test]
    async fn ready_watches_observe_creation_and_direct_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let world = LocalFs::new(&root);
        let missing = root.join("new");
        let mut file = world
            .watch(ReviewedPath {
                path: &missing,
                canonical: &missing,
            })
            .await
            .unwrap();
        let mut folder = world
            .watch(ReviewedPath {
                path: &root,
                canonical: &root,
            })
            .await
            .unwrap();
        std::fs::write(&missing, b"created").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::try_join!(file.changed(), folder.changed())
        })
        .await
        .expect("native change notification")
        .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn retargeted_alias_cannot_deliver_queued_notifications() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let external = tempfile::tempdir().unwrap();
        let world = LocalFs::new(&root);
        let original = root.join("original");
        std::fs::write(&original, b"original").unwrap();
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&original, &alias).unwrap();
        let mut file = world
            .watch(ReviewedPath {
                path: &alias,
                canonical: &original,
            })
            .await
            .unwrap();
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(external.path(), &alias).unwrap();
        std::fs::write(&original, b"changed").unwrap();
        let err = tokio::time::timeout(std::time::Duration::from_secs(5), file.changed())
            .await
            .expect("native change notification")
            .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Denied);
    }
}
