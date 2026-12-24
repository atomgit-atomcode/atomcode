//! Whether the working directories of a listing still exist, without letting one
//! slow drive hold the listing up.
//!
//! A history names the same few directories over and over, and any of them may be
//! on a drive that answers in seconds or not at all: a mapped share that is
//! offline, a disk asleep. So a listing asks here once for all its rows. Each
//! directory is probed once, side by side, and only for [`PATIENCE`]; one that
//! has not answered by then keeps its last answer, or counts as there — a slow
//! drive must not hide a person's history.
//!
//! A directory that answers promptly is never remembered: the next listing looks
//! again, so one that was just removed is seen at once. Only slow ones are, and
//! they are refreshed behind the listing instead of in front of it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::CatalogEntry;

/// The longest one listing waits for its directories, all of them together.
const PATIENCE: Duration = Duration::from_millis(300);
/// A probe that took this long is a slow drive's.
const SLOW: Duration = Duration::from_millis(50);
/// How long a slow drive's answer stands before it is asked again.
const REFRESH: Duration = Duration::from_secs(30);
const WORKERS: usize = 16;

/// Which working directories of a listing are gone.
#[derive(Debug, Default)]
pub struct WorkingDirs {
    gone: HashSet<PathBuf>,
}

impl WorkingDirs {
    /// Ask about every directory `entries` names. Blocks, briefly.
    pub fn of<'a>(entries: impl IntoIterator<Item = &'a CatalogEntry>) -> Self {
        static PROBER: OnceLock<Prober> = OnceLock::new();
        let dirs = entries.into_iter().map(|e| e.working_dir.as_path());
        PROBER
            .get_or_init(|| Prober::new(super::manager::directory_available))
            .ask(dirs)
    }

    /// [`CatalogEntry::working_directory_available`], as of this listing.
    pub fn available(&self, entry: &CatalogEntry) -> bool {
        !self.gone.contains(&entry.working_dir)
    }
}

/// Why a directory is probed.
#[derive(Clone, Copy, PartialEq)]
enum For {
    /// A listing waits for the answer.
    Listing,
    /// Its remembered answer ran out, and nobody waits.
    Refresh,
}

/// What is known of a slow directory. A prompt one has no record.
#[derive(Default)]
struct Slow {
    answer: Option<(bool, Instant)>,
    /// A probe has started and not answered, so no second one is sent after it.
    /// Never set for a directory that only stands in a queue: the workers ahead
    /// of it may never come back, and it would not be looked at again.
    asking: bool,
}

impl Slow {
    fn due(&self) -> bool {
        !self.asking && self.answer.is_none_or(|(_, at)| at.elapsed() >= REFRESH)
    }
}

type Records = Arc<Mutex<HashMap<PathBuf, Slow>>>;
type Queue = Arc<Mutex<VecDeque<PathBuf>>>;

struct Prober {
    probe: fn(&Path) -> bool,
    slow: Records,
}

impl Prober {
    fn new(probe: fn(&Path) -> bool) -> Self {
        Self {
            probe,
            slow: Records::default(),
        }
    }

    fn ask<'a>(&self, dirs: impl Iterator<Item = &'a Path>) -> WorkingDirs {
        let dirs: HashSet<&Path> = dirs.collect();
        let mut out = WorkingDirs::default();
        let (mut now, mut later) = (VecDeque::new(), VecDeque::new());
        {
            let slow = lock(&self.slow);
            for dir in dirs {
                let Some(record) = slow.get(dir) else {
                    now.push_back(dir.to_path_buf());
                    continue;
                };
                if record.answer.is_some_and(|(there, _)| !there) {
                    out.gone.insert(dir.to_path_buf());
                }
                if record.due() {
                    later.push_back(dir.to_path_buf());
                }
            }
        }
        drop(self.send(later, For::Refresh));

        let mut waiting: HashSet<PathBuf> = now.iter().cloned().collect();
        let (answers, queue) = self.send(now, For::Listing);
        let deadline = Instant::now() + PATIENCE;
        while !waiting.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            match answers.recv_timeout(left) {
                Ok((dir, there)) => {
                    waiting.remove(&dir);
                    if !there {
                        out.gone.insert(dir);
                    }
                }
                // No worker could be started: nothing is out, and nothing known.
                Err(mpsc::RecvTimeoutError::Disconnected) => return out,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
        if !waiting.is_empty() {
            // Workers answer under this lock, so what is not in the channel now
            // is still out.
            let mut slow = lock(&self.slow);
            // Not begun: left to the next listing, which has workers of its own.
            for dir in lock(&queue).drain(..) {
                waiting.remove(&dir);
            }
            for (dir, there) in answers.try_iter() {
                waiting.remove(&dir);
                if !there {
                    out.gone.insert(dir);
                }
            }
            for dir in waiting {
                slow.entry(dir).or_default().asking = true;
            }
        }
        out
    }

    /// Probe `dirs` on threads of their own. The answers come back on the
    /// channel, and a slow one is kept whether or not anybody still listens.
    /// The queue holds the directories no worker has taken yet.
    fn send(&self, dirs: VecDeque<PathBuf>, why: For) -> (mpsc::Receiver<(PathBuf, bool)>, Queue) {
        let (answer, answers) = mpsc::channel();
        let workers = dirs.len().min(WORKERS);
        let queue = Arc::new(Mutex::new(dirs));
        for _ in 0..workers {
            let (probe, records) = (self.probe, self.slow.clone());
            let (queue, answer) = (queue.clone(), answer.clone());
            let worker = move || loop {
                let Some(dir) = lock(&queue).pop_front() else {
                    return;
                };
                match lock(&records).get_mut(&dir) {
                    // It stood in the queue while a later listing had it asked.
                    record if why == For::Refresh && !record.as_ref().is_some_and(|r| r.due()) => {
                        continue;
                    }
                    Some(record) => record.asking = true,
                    None => {}
                }
                let asked = Instant::now();
                let there = probe(&dir);
                let mut records = lock(&records);
                if asked.elapsed() >= SLOW {
                    let answer = Some((there, Instant::now()));
                    records.insert(
                        dir.clone(),
                        Slow {
                            answer,
                            asking: false,
                        },
                    );
                } else {
                    records.remove(&dir);
                }
                let _ = answer.send((dir, there));
            };
            let thread = std::thread::Builder::new().name("working-dirs".into());
            let _ = thread.spawn(worker);
        }
        (answers, queue)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn gone(prober: &Prober, dirs: &[&str]) -> Vec<String> {
        let found = prober.ask(dirs.iter().map(Path::new)).gone;
        let mut found: Vec<_> = found.iter().map(|d| d.display().to_string()).collect();
        found.sort();
        found
    }

    #[test]
    fn a_directory_is_probed_once_a_listing_and_looked_at_again_the_next() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static REMOVED: AtomicBool = AtomicBool::new(false);
        let prober = Prober::new(|_| {
            ASKED.fetch_add(1, Ordering::SeqCst);
            !REMOVED.load(Ordering::SeqCst)
        });
        assert!(gone(&prober, &["/a"; 100]).is_empty());
        assert_eq!(ASKED.load(Ordering::SeqCst), 1);
        REMOVED.store(true, Ordering::SeqCst);
        assert_eq!(gone(&prober, &["/a"; 100]), ["/a"]);
        assert_eq!(ASKED.load(Ordering::SeqCst), 2);
    }

    /// A drive that does not answer holds one listing for `PATIENCE`, the next
    /// not at all, and hides nothing; its answer counts once it is in.
    #[test]
    fn a_drive_that_does_not_answer_holds_nobody_up() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static ANSWER: AtomicBool = AtomicBool::new(false);
        let prober = Prober::new(|dir| {
            if dir.starts_with("/slow") {
                ASKED.fetch_add(1, Ordering::SeqCst);
                while !ANSWER.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            false
        });
        let began = Instant::now();
        assert_eq!(gone(&prober, &["/slow/x", "/gone"]), ["/gone"]);
        assert!(began.elapsed() >= PATIENCE);
        assert!(began.elapsed() < PATIENCE * 10);

        let began = Instant::now();
        assert_eq!(gone(&prober, &["/slow/x", "/gone"]), ["/gone"]);
        assert!(began.elapsed() < PATIENCE, "the second waited again");
        assert_eq!(ASKED.load(Ordering::SeqCst), 1, "a second probe was sent");

        ANSWER.store(true, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(10);
        while gone(&prober, &["/slow/x"]).is_empty() {
            assert!(Instant::now() < until, "the late answer was lost");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Every worker of a listing stuck on a dead drive: the directories queued
    /// behind them are on their own drives, and the next listing asks them.
    #[test]
    fn a_directory_queued_behind_stuck_ones_is_asked_by_the_next_listing() {
        static STUCK: AtomicUsize = AtomicUsize::new(0);
        static RELEASE: AtomicBool = AtomicBool::new(false);
        fn probe(dir: &Path) -> bool {
            if dir.starts_with("/stuck") {
                STUCK.fetch_add(1, Ordering::SeqCst);
                while !RELEASE.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            false
        }
        // More than there are workers, so some stay queued whatever the order.
        let dirs: Vec<PathBuf> = (0..WORKERS * 2)
            .map(|n| PathBuf::from(format!("/stuck/{n}")))
            .collect();
        let long_ago = Instant::now().checked_sub(REFRESH);
        // Directories never asked about, then ones whose slow answer ran out.
        for known in [None, long_ago.map(|at| (true, at))] {
            STUCK.store(0, Ordering::SeqCst);
            let prober = Prober::new(probe);
            if known.is_some() {
                for dir in &dirs {
                    let (answer, asking) = (known, false);
                    lock(&prober.slow).insert(dir.clone(), Slow { answer, asking });
                }
            }
            for listing in 1..=2 {
                prober.ask(dirs.iter().map(PathBuf::as_path));
                let until = Instant::now() + Duration::from_secs(10);
                while STUCK.load(Ordering::SeqCst) < WORKERS * listing {
                    assert!(Instant::now() < until, "queued ones were never asked");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            prober.ask(dirs.iter().map(PathBuf::as_path));
            assert_eq!(gone(&prober, &["/gone"]), ["/gone"]);

            // The first listing's workers, free again, find nothing left to do.
            RELEASE.store(true, Ordering::SeqCst);
            let until = Instant::now() + Duration::from_secs(10);
            while Arc::strong_count(&prober.slow) > 1 {
                assert!(Instant::now() < until, "the workers never finished");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(STUCK.load(Ordering::SeqCst), WORKERS * 2, "asked twice");
            RELEASE.store(false, Ordering::SeqCst);
        }
    }
}
