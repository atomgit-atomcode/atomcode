//! Keep one bounded, private copy when a job outgrows its live tail. The
//! reader writes raw bytes in process order. Only a poll in the originating
//! artifact store can publish them, after shell decoding and sanitization.
use super::MAX_OUTPUT_BYTES;
use crate::tools::output_artifact::BackgroundScope;
use crate::tools::{ArtifactMiddleware, ArtifactStore};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

const MAX_JOB_BYTES: usize = 16 * 1024 * 1024;

/// Anonymous files go away with the job (including drop, kill and eviction).
/// Small commands and hosts without output artifacts never create a file.
pub(super) struct Capture {
    owner: Arc<ArtifactStore>,
    file: Option<Arc<Mutex<File>>>,
    failure: Option<&'static str>,
}

impl Capture {
    pub(super) fn new(owner: Arc<ArtifactStore>) -> Self {
        Self {
            owner,
            file: None,
            failure: None,
        }
    }

    pub(super) fn append(&mut self, tail: &[u8], total: usize, bytes: &[u8]) {
        if self.failure.is_some() || total <= MAX_OUTPUT_BYTES {
            return;
        }
        // Preserve the prefix even if one very large chunk crosses both
        // limits. Once full, a watcher can run indefinitely without growing it.
        let prior = total - bytes.len();
        if prior >= MAX_JOB_BYTES {
            return;
        }
        let keep = bytes.len().min(MAX_JOB_BYTES - prior);
        if self.write(tail, &bytes[..keep]).is_err() {
            self.failure = Some("could not write the background capture");
            self.file = None;
        }
    }

    fn write(&mut self, tail: &[u8], bytes: &[u8]) -> io::Result<()> {
        if let Some(file) = &self.file {
            return file.lock().unwrap().write_all(bytes);
        }
        // On the first overflow the tail still contains the entire prefix.
        let mut file = tempfile::tempfile()?;
        file.write_all(tail)?;
        file.write_all(bytes)?;
        self.file = Some(Arc::new(Mutex::new(file)));
        Ok(())
    }

    pub(super) fn snapshot(
        &self,
        preview: &ArtifactMiddleware,
        delivered: usize,
        output: &super::Buf,
        terminal: bool,
    ) -> Option<Snapshot> {
        if !Arc::ptr_eq(&self.owner, &preview.store) {
            return None;
        }
        if let Some(reason) = self.failure {
            return Some(Snapshot::Unavailable(reason));
        }
        // A series of small increments can also add up to a long report.
        // If it still fits the tail, the terminal poll needs no file read.
        if terminal
            && delivered > 0
            && output.total > crate::tools::THRESHOLD_BYTES
            && output.total == output.tail.len()
        {
            return Some(Snapshot::Memory(output.tail.clone()));
        }
        // While running, recover only an increment the in-memory tail could
        // not cover. Publish one complete transcript on final collection.
        let start = if terminal { 0 } else { delivered };
        let scope = if output.total > MAX_JOB_BYTES {
            if !terminal {
                return Some(Snapshot::Unavailable(
                    "job exceeded 16 MiB. The final poll can recover the first 16 MiB",
                ));
            }
            BackgroundScope::Prefix
        } else if terminal {
            BackgroundScope::Whole
        } else {
            BackgroundScope::Increment
        };
        Some(Snapshot::Range {
            file: self.file.clone()?,
            start,
            len: output.total.min(MAX_JOB_BYTES) - start,
            scope,
        })
    }
}

pub(super) enum Snapshot {
    Unavailable(&'static str),
    Memory(Vec<u8>),
    Range {
        file: Arc<Mutex<File>>,
        start: usize,
        len: usize,
        scope: BackgroundScope,
    },
}

impl Snapshot {
    /// Only the bounded range present at poll time is read. The store and
    /// output locks are released before this, and before any artifact writes.
    pub(super) fn read(self) -> Result<(Vec<u8>, BackgroundScope), &'static str> {
        let (file, start, len, scope) = match self {
            Self::Unavailable(reason) => return Err(reason),
            Self::Memory(bytes) => return Ok((bytes, BackgroundScope::Whole)),
            Self::Range {
                file,
                start,
                len,
                scope,
            } => (file, start, len, scope),
        };
        let mut bytes = vec![0; len];
        let mut file = file.lock().unwrap();
        let result = file
            .seek(SeekFrom::Start(start as u64))
            .and_then(|_| file.read_exact(&mut bytes));
        // Polling a running job must not shift the next write into its prefix.
        file.seek(SeekFrom::End(0))
            .and(result)
            .map_err(|_| "could not read the background capture")?;
        Ok((bytes, scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::bash::background::Buf;

    #[test]
    fn a_watcher_keeps_a_bounded_prefix_and_discloses_the_gap() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ArtifactStore::new(dir.path()));
        let preview = ArtifactMiddleware::new(store.clone());
        let mut output = Buf {
            capture: Some(Capture::new(store)),
            ..Default::default()
        };
        output.append(b"first");
        let chunk = vec![b'a'; 1024 * 1024];
        for _ in 0..17 {
            output.append(&chunk);
        }
        output.append(b"last");
        assert_eq!(output.tail.len(), MAX_OUTPUT_BYTES);
        assert!(output.tail.ends_with(b"last"));
        let capture = output.capture.as_ref().unwrap();
        assert!(capture
            .snapshot(&preview, 0, &output, false)
            .unwrap()
            .read()
            .is_err());
        let (bytes, scope) = capture
            .snapshot(&preview, 0, &output, true)
            .unwrap()
            .read()
            .unwrap();
        assert_eq!(bytes.len(), MAX_JOB_BYTES);
        assert!(bytes.starts_with(b"first"));
        assert!(matches!(scope, BackgroundScope::Prefix));
    }
}
