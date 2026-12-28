//! Reading the small files a catalog scan is made of, once each.
//!
//! The whole-scan cache answers only while nothing under the root changes, and a
//! conversation in progress changes something with every line it logs. Each file
//! is therefore remembered by itself as well: a scan opens the ones that changed
//! and no others. On a disk, or behind a virus scanner, where one open costs
//! milliseconds, that is the difference between a list and a wait.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use super::*;
use crate::session::side_by_side;

/// A file touched this recently is not remembered: a second write of the same
/// size could fall within its file system's clock tick and go unseen.
const SETTLED: Duration = Duration::from_secs(2);

/// What a file looked like when it was read, as far as a directory listing says.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Print {
    modified: SystemTime,
    created: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    identity: Option<MetaFingerprint>,
}

impl Print {
    pub(super) fn of(metadata: &fs::Metadata) -> Option<Self> {
        Some(Self {
            modified: metadata.modified().ok()?,
            created: metadata.created().ok(),
            len: metadata.len(),
            #[cfg(unix)]
            identity: MetaFingerprint::from_metadata(metadata),
        })
    }

    fn settled(&self) -> bool {
        self.modified.elapsed().is_ok_and(|age| age >= SETTLED)
    }
}

/// What the files a session's name is found in looked like: its index and its
/// conversation, in every format one may be stored in.
#[derive(Clone, PartialEq, Eq)]
pub struct ConversationPrint(Vec<Option<Print>>);

impl SessionManager {
    /// A word for everything a page shows of a session as it is stored now — the
    /// conversation and what is kept beside it — that a reader can hand back to ask
    /// whether any of it changed. `None` where [`Self::conversation_print`] has none.
    pub fn stored_mark(&self, id: &str) -> Option<String> {
        use std::hash::{Hash, Hasher};
        let mut prints = self.conversation_print(id)?.0;
        for path in [self.presentation_path(id), self.todo_sidecar_path(id)] {
            prints.push(match fs::symlink_metadata(path.ok()?) {
                Ok(metadata) => Some(Print::of(&metadata).filter(Print::settled)?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return None,
            });
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for print in prints {
            print
                .map(|print| (print.modified, print.created, print.len))
                .hash(&mut hasher);
        }
        Some(format!("{:016x}", hasher.finish()))
    }

    /// The session's files as they are now, to tell later whether something
    /// found in them still holds. `None` if they cannot vouch for that: none is
    /// there, one cannot be looked at, or one was written a moment ago.
    pub fn conversation_print(&self, id: &str) -> Option<ConversationPrint> {
        let paths = [
            self.meta_path(id),
            self.events_path(id),
            self.snapshot_path(id),
            self.legacy_path(id),
        ];
        let mut prints = Vec::with_capacity(paths.len());
        for path in paths {
            prints.push(match fs::symlink_metadata(path.ok()?) {
                Ok(metadata) => Some(Print::of(&metadata).filter(Print::settled)?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return None,
            });
        }
        prints
            .iter()
            .any(Option::is_some)
            .then_some(ConversationPrint(prints))
    }
}

/// How much of the files being read side by side is in memory at once. Nearly
/// all are a few kilobytes and never wait here; a legacy session is read whole
/// and may be as large as this, and is then read alone.
static IN_MEMORY: Budget = Budget::new(MAX_LEGACY_SESSION_BYTES as u64);

struct Budget {
    limit: u64,
    used: Mutex<u64>,
    freed: Condvar,
}

struct Share<'a>(&'a Budget, u64);

impl Budget {
    const fn new(limit: u64) -> Self {
        Self {
            limit,
            used: Mutex::new(0),
            freed: Condvar::new(),
        }
    }

    /// Wait until `bytes` more fit. A file of unknown size counts as the largest.
    fn take(&self, bytes: Option<u64>) -> Share<'_> {
        let bytes = bytes.unwrap_or(self.limit).min(self.limit);
        let used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        let mut used = self
            .freed
            .wait_while(used, |used| *used + bytes > self.limit)
            .unwrap_or_else(PoisonError::into_inner);
        *used += bytes;
        Share(self, bytes)
    }
}

impl Drop for Share<'_> {
    fn drop(&mut self) {
        *self.0.used.lock().unwrap_or_else(PoisonError::into_inner) -= self.1;
        self.0.freed.notify_all();
    }
}

/// One file to read for one session.
pub(super) struct Source {
    pub bucket: String,
    pub id: String,
    pub legacy: bool,
    /// The file read, and its print in the listing.
    pub file: PathBuf,
    pub print: Option<Print>,
    /// The file a problem is reported against.
    pub listed: PathBuf,
}

#[derive(Clone)]
enum Parsed {
    Native(Box<SessionMeta>),
    Legacy(LegacyCatalogMeta),
    /// Not a session, and not one until the file changes.
    Refused(CatalogDiagnosticKind, String),
    /// Whether an event log holds a prompt ([`SessionManager::logs_a_prompt`]).
    Prompt(bool),
}

type Remembered = HashMap<PathBuf, (Print, Parsed)>;

fn remembered() -> std::sync::MutexGuard<'static, Remembered> {
    static FILES: OnceLock<Mutex<Remembered>> = OnceLock::new();
    FILES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn recall(file: &Path, print: Option<Print>) -> Option<Parsed> {
    let files = remembered();
    let (known, parsed) = files.get(file)?;
    (Some(*known) == print).then(|| parsed.clone())
}

fn remember(file: &Path, print: Option<Print>, parsed: &Parsed) {
    if let Some(print) = print.filter(Print::settled) {
        remembered().insert(file.to_path_buf(), (print, parsed.clone()));
    }
}

/// Read what the listings in `partials` found under `scope`.
pub(super) fn read(scope: &Path, partials: &mut [BucketPartial]) -> BucketPartial {
    let sources: Vec<Source> = partials
        .iter_mut()
        .flat_map(|partial| std::mem::take(&mut partial.sources))
        .collect();
    let answers = side_by_side(&sources, read_one);

    let mut out = BucketPartial::default();
    let mut live = HashSet::new();
    for (source, answer) in sources.into_iter().zip(answers) {
        out.uncertain |= answer.uncertain;
        let key = (source.bucket.clone(), source.id);
        match answer.parsed {
            Parsed::Native(meta) => {
                let slot = out.sessions.entry(key).or_default();
                slot.native = Some(*meta);
                slot.unindexed_conversation = answer.unindexed;
            }
            Parsed::Legacy(meta) => out.sessions.entry(key).or_default().legacy = Some(meta),
            Parsed::Refused(kind, message) => out.diagnostics.push(CatalogDiagnostic {
                project_bucket: Some(source.bucket),
                path: source.listed,
                kind,
                message,
            }),
            Parsed::Prompt(_) => {}
        }
        live.extend(answer.log);
        live.insert(source.file);
    }
    // A file that is gone is not kept in memory.
    remembered().retain(|file, _| live.contains(file) || !file.starts_with(scope));
    out
}

struct Answer {
    parsed: Parsed,
    unindexed: bool,
    uncertain: bool,
    /// The event log that was looked into, if it was.
    log: Option<PathBuf>,
}

fn read_one(source: &Source) -> Answer {
    let manager = SessionManager::with_root(source.file.parent().unwrap_or(Path::new("")));
    let parsed = recall(&source.file, source.print).unwrap_or_else(|| {
        #[cfg(test)]
        tests::READS.lock().unwrap().push(source.file.clone());
        let _share = IN_MEMORY.take(source.print.map(|print| print.len));
        let read = if source.legacy {
            read_legacy_catalog_meta(&source.file, &source.id).map(Parsed::Legacy)
        } else {
            manager.read_meta(&source.id).map(|mut meta| {
                // No listing shows them, and they are most of a long session's index.
                meta.turn_stats = Vec::new();
                Parsed::Native(Box::new(meta))
            })
        };
        let parsed = read.unwrap_or_else(|error| {
            let problem = catalog_diagnostic_from_error(None, PathBuf::new(), error);
            Parsed::Refused(problem.kind, problem.message)
        });
        // A failed read says nothing about the file; the next scan tries again.
        if !matches!(parsed, Parsed::Refused(CatalogDiagnosticKind::Io, _)) {
            remember(&source.file, source.print, &parsed);
        }
        parsed
    });
    let mut answer = Answer {
        parsed,
        unindexed: false,
        uncertain: false,
        log: None,
    };
    // Only a session whose index never saw a turn commit is read further. A log
    // that cannot be read now (a writer holds it) is not listed this time and
    // marks the scan uncertain, so the next one reads it again; a damaged or
    // newer log is a settled "no".
    let Parsed::Native(meta) = &answer.parsed else {
        return answer;
    };
    if meta.message_count != 0
        || meta.turn_count != 0
        || meta.parent.is_some()
        || meta.needs_newer_version()
        || !manager.is_event_session(&source.id)
    {
        return answer;
    }
    let Ok(log) = manager.events_path(&source.id) else {
        return answer;
    };
    // Asked of the file, not the listing: Windows leaves a listing behind while
    // a writer has the file open.
    let print = fs::symlink_metadata(&log).ok().and_then(|m| Print::of(&m));
    match recall(&log, print) {
        Some(Parsed::Prompt(found)) => answer.unindexed = found,
        _ => {
            let _share = IN_MEMORY.take(print.map(|print| print.len));
            let found = match manager.logs_a_prompt(&source.id) {
                Ok(found) => Some(found),
                Err(SessionStoreError::Io { .. }) => None,
                Err(_) => Some(false),
            };
            answer.unindexed = found == Some(true);
            match found {
                Some(found) => remember(&log, print, &Parsed::Prompt(found)),
                None => answer.uncertain = true,
            }
        }
    }
    answer.log = Some(log);
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every file read, by every test in this process: ask about your own root.
    pub(super) static READS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    fn reads(root: &Path) -> Vec<String> {
        let mut reads = READS.lock().unwrap();
        let (own, others): (Vec<_>, Vec<_>) =
            reads.drain(..).partition(|file| file.starts_with(root));
        *reads = others;
        let name = |f: PathBuf| f.file_name().unwrap().to_string_lossy().into_owned();
        let mut own: Vec<_> = own.into_iter().map(name).collect();
        own.sort();
        own
    }

    fn age(file: &Path) {
        let file = fs::OpenOptions::new().write(true).open(file).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
    }

    fn names(root: &Path) -> Vec<String> {
        let scan = SessionManager::scan_catalog(root);
        let mut names: Vec<_> = scan.entries.into_iter().map(|e| e.name).collect();
        names.sort();
        names
    }

    #[test]
    fn a_scan_reads_only_the_files_that_changed() {
        let root = tempfile::tempdir().unwrap();
        let bucket = root.path().join("0123456789abcdef");
        let manager = SessionManager::with_root(&bucket);
        let meta = |id: &str, name: &str| {
            let mut meta = SessionMeta::new(id, "/p", 1);
            meta.name = name.into();
            meta.message_count = 1;
            manager.write_meta(&meta).unwrap();
            age(&manager.meta_path(id).unwrap());
        };
        for i in 0..40 {
            meta(&format!("s{i:02}"), "one");
        }
        fs::write(bucket.join("bad.json"), "{").unwrap();
        age(&bucket.join("bad.json"));
        assert_eq!(names(root.path()).len(), 40);
        assert_eq!(reads(root.path()).len(), 41);

        // A conversation logging a line used to have every file read again.
        fs::write(bucket.join("s00.jsonl"), "{}").unwrap();
        let scan = SessionManager::scan_catalog(root.path());
        assert_eq!(scan.entries.len(), 40);
        assert!(scan
            .diagnostics
            .iter()
            .any(|d| d.path.ends_with("bad.json")));
        assert!(reads(root.path()).is_empty());

        meta("s07", "two");
        fs::remove_file(manager.meta_path("s08").unwrap()).unwrap();
        let found = names(root.path());
        assert_eq!(found.len(), 39);
        assert_eq!(found.last().unwrap(), "two");
        assert_eq!(reads(root.path()), ["s07.meta"]);
        let gone = manager.meta_path("s08").unwrap();
        assert!(
            !remembered().contains_key(&gone),
            "kept a file that is gone"
        );
    }

    /// Two writes of one size within a clock tick look alike, so a file just
    /// written is read again until it has settled.
    #[test]
    fn a_file_just_written_is_not_remembered() {
        let root = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(root.path().join("0123456789abcdef"));
        manager.write_meta(&SessionMeta::new("s", "/p", 1)).unwrap();
        for _ in 0..2 {
            let scan = SessionManager::scan_catalog_bucket(root.path(), "0123456789abcdef");
            assert_eq!(scan.entries.len(), 1);
            assert_eq!(reads(root.path()), ["s.meta"]);
        }
    }

    #[test]
    fn files_read_side_by_side_stay_within_the_budget() {
        let budget = Budget::new(100);
        let (held, peak) = (Mutex::new(0u64), Mutex::new(0u64));
        // The last two are larger than the budget and of unknown size: alone.
        let mut sizes = vec![Some(40); 60];
        sizes.extend([Some(1_000), None]);
        side_by_side(&sizes, |size| {
            let share = budget.take(*size);
            let now = {
                let mut held = held.lock().unwrap();
                *held += share.1;
                *held
            };
            let mut peak = peak.lock().unwrap();
            *peak = now.max(*peak);
            drop(peak);
            std::thread::sleep(Duration::from_millis(1));
            *held.lock().unwrap() -= share.1;
        });
        assert!(*peak.lock().unwrap() <= 100);
        assert_eq!(*budget.used.lock().unwrap(), 0);
    }

    #[test]
    fn side_by_side_keeps_the_order() {
        let items: Vec<usize> = (0..1_000).collect();
        let doubled = side_by_side(&items, |n| n * 2);
        assert!(doubled.iter().enumerate().all(|(at, n)| *n == at * 2));
        assert_eq!(doubled.len(), 1_000);
        assert!(side_by_side(&[] as &[usize], |n| *n).is_empty());
    }
}
