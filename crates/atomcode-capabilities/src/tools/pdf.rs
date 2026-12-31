//! PDF text for `read_file`, extracted in a child process.
//!
//! # Why a child process
//!
//! A PDF is a file from anywhere, and its parser is a large body of code that
//! has not met every malformed file there is. The release profile aborts on
//! panic, and a stack overflow ends the process whatever the profile says, so a
//! parser running in this process would take the whole agent — and the user's
//! session — down with one bad file. A timeout cannot stop a thread stuck in a
//! parse loop either. In a child all three stay the child's problem: it is
//! killed at the deadline or on cancel, and a crash comes back as "this PDF
//! could not be read".
//!
//! # Who provides the worker
//!
//! The worker is the host's own executable started again with
//! [`WORKER_ENV`] set: its `main` calls [`run_worker_if_requested`] (feature
//! `pdf`) first thing and calls [`register_worker`] with its own path. Whether
//! "this executable can parse PDFs" is a fact about the binary, not about any
//! session, so it is registered once per process. A host that registers nothing
//! — a library embedded in an app that cannot start itself again — keeps the
//! previous behaviour: `read_file` treats a PDF as binary and offers the shell
//! converters.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// Set (to [`PROTOCOL`]) in the worker's environment. Its value is a protocol
/// version: a host replaced on disk by an upgrade starts the new binary as its
/// worker, and a version it does not speak is refused instead of misread.
pub const WORKER_ENV: &str = "ATOMCODE_INTERNAL_PDF_WORKER";
const PROTOCOL: &str = "1";

/// Extracted text above this is cut, as for the Office formats.
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
/// What the parent accepts on the pipe: the capped text plus its JSON escaping
/// and the rest of the reply. Anything longer is not a worker speaking.
const MAX_REPLY_BYTES: u64 = 3 * MAX_TEXT_BYTES as u64;
/// The largest files observed take about a second; a minute is a parser that
/// is not going to finish.
const DEADLINE: Duration = Duration::from_secs(60);
/// Peak memory seen on large scanned gazettes is about 250 MB per worker. Two
/// at once bounds what a burst of parallel reads can cost.
const CONCURRENT_WORKERS: usize = 2;

static WORKER: OnceLock<PathBuf> = OnceLock::new();

/// Name the executable that answers to [`WORKER_ENV`]. The first call wins;
/// a process has one executable.
pub fn register_worker(program: PathBuf) {
    let _ = WORKER.set(program);
}

/// Whether this process can read PDFs, which decides what `read_file`'s
/// description promises.
pub(crate) fn available() -> bool {
    WORKER.get().is_some()
}

/// The worker's reply, one JSON document on stdout.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Text {
        pages: u32,
        /// Markdown, with `<!-- Page N -->` where page N begins.
        text: String,
        truncated: bool,
        /// 1-based pages whose text layer is missing or unreliable.
        needs_ocr: Vec<u32>,
        /// Fonts without a usable Unicode map: characters may be wrong.
        encoding_issues: bool,
    },
    Encrypted,
    NotAPdf,
    Failed(String),
}

/// Text taken out of a PDF, with the note that tells the model what it is
/// reading and where it cannot be trusted.
pub(crate) struct Extracted {
    pub note: String,
    pub text: String,
}

/// Extract the text of `bytes`. `None` when this process has no worker; the
/// caller then treats the file as it always did.
pub(crate) async fn extract(
    bytes: Vec<u8>,
    cancel: &CancellationToken,
) -> Option<Result<Extracted, String>> {
    let program = WORKER.get()?;
    Some(extract_with(program, bytes, cancel, DEADLINE).await)
}

async fn extract_with(
    program: &std::path::Path,
    bytes: Vec<u8>,
    cancel: &CancellationToken,
    deadline: Duration,
) -> Result<Extracted, String> {
    static SLOTS: Semaphore = Semaphore::const_new(CONCURRENT_WORKERS);
    let _slot = tokio::select! {
        slot = SLOTS.acquire() => slot.map_err(|_| "the PDF reader is shutting down".to_string())?,
        _ = cancel.cancelled() => return Err("cancelled".into()),
    };

    let mut command = tokio::process::Command::new(program);
    command
        .env(WORKER_ENV, PROTOCOL)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // A worker started from a windowless host (the daemon under an editor)
        // must not flash a console of its own.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("the PDF reader could not be started ({e})"))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");

    let work = async {
        // Feed and drain at once: a worker that answers before reading all of
        // its input must not deadlock against a full pipe.
        let feed = async move {
            // A worker that exits early closes the pipe; its reply says why.
            let _ = stdin.write_all(&bytes).await;
            drop(stdin);
        };
        let drain = async {
            let mut reply = Vec::new();
            stdout
                .take(MAX_REPLY_BYTES + 1)
                .read_to_end(&mut reply)
                .await
                .map(|_| reply)
        };
        let ((), reply) = tokio::join!(feed, drain);
        let status = child.wait().await;
        (reply, status)
    };
    let (reply, status) = tokio::select! {
        done = tokio::time::timeout(deadline, work) => match done {
            Ok(done) => done,
            Err(_) => return Err(format!(
                "the PDF reader did not finish within {} seconds",
                deadline.as_secs()
            )),
        },
        _ = cancel.cancelled() => return Err("cancelled".into()),
    };
    // On both early returns above `child` is dropped with the future, and
    // `kill_on_drop` ends it.

    let reply = reply.map_err(|e| format!("the PDF reader's reply was lost ({e})"))?;
    if reply.len() as u64 > MAX_REPLY_BYTES {
        return Err("the PDF reader's reply was too large".into());
    }
    let reply: Reply = match serde_json::from_slice(&reply) {
        Ok(reply) => reply,
        Err(_) => {
            return Err(match status {
                Ok(status) if !status.success() => {
                    format!("the PDF parser stopped on this file ({status})")
                }
                _ => "the PDF reader gave no usable answer".into(),
            })
        }
    };
    match reply {
        Reply::Text {
            pages,
            text,
            truncated,
            needs_ocr,
            encoding_issues,
        } => Ok(Extracted {
            note: note(pages, truncated, &needs_ocr, encoding_issues),
            text,
        }),
        Reply::Encrypted => Err("it is password-protected".into()),
        Reply::NotAPdf => Err("it is not a valid PDF".into()),
        Reply::Failed(why) => Err(why),
    }
}

fn note(pages: u32, truncated: bool, needs_ocr: &[u32], encoding_issues: bool) -> String {
    let mut note = format!(
        "[Text extracted from a PDF ({pages} page{}). Headings and tables are rendered as \
         Markdown; `<!-- Page N -->` marks where page N begins. Images are not included.",
        if pages == 1 { "" } else { "s" }
    );
    if truncated {
        note.push_str(" The text was cut at 16 MiB.");
    }
    note.push(']');
    if !needs_ocr.is_empty() {
        note.push_str(&format!(
            "\n[Warning: {} scanned or {} no reliable text layer, so its text below may \
             be missing, or have dropped digits and garbled characters. Do not rely on \
             figures from {}; tell the user and ask them to confirm, or to provide a text \
             version.]",
            if needs_ocr.len() == 1 {
                format!("page {} is", needs_ocr[0])
            } else {
                format!("pages {} are", page_ranges(needs_ocr))
            },
            if needs_ocr.len() == 1 { "has" } else { "have" },
            if needs_ocr.len() == 1 {
                "that page"
            } else {
                "those pages"
            },
        ));
    } else if encoding_issues {
        note.push_str(
            "\n[Warning: some fonts in this PDF have no reliable character map; a few \
             characters may be wrong. Check exact figures and names against the user.]",
        );
    }
    note
}

/// `[2, 5, 6, 9, 10, 11]` → `2, 5-6, 9-11`.
fn page_ranges(pages: &[u32]) -> String {
    let mut sorted = pages.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out = Vec::new();
    let mut iter = sorted.into_iter().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&(end + 1)) {
            end = iter.next().unwrap();
        }
        out.push(if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
    }
    out.join(", ")
}

/// Be the worker, when this process was started as one: read a PDF on stdin,
/// write a [`Reply`] on stdout, exit. Returns `false` (doing nothing) in any
/// other process. Call it at the top of `main`, before threads, logging or a
/// runtime: the worker needs none of them.
#[cfg(feature = "pdf")]
pub fn run_worker_if_requested() -> bool {
    use std::io::{Read, Write};

    let Some(version) = std::env::var_os(WORKER_ENV) else {
        return false;
    };
    // Whoever started this one stops it at `DEADLINE`, unless it is gone itself: then
    // a file that never finishes parsing would keep a core busy for good.
    std::thread::spawn(|| {
        std::thread::sleep(DEADLINE + Duration::from_secs(30));
        std::process::exit(1);
    });
    let reply = if version != PROTOCOL {
        Reply::Failed("the PDF reader is a different version; restart to use the new one".into())
    } else {
        let mut bytes = Vec::new();
        // `read_file` never sends more than its in-memory cap; the bound here
        // only keeps a misused worker from reading forever.
        match std::io::stdin()
            .lock()
            .take(super::read::MAX_IN_MEMORY_BYTES + 1)
            .read_to_end(&mut bytes)
        {
            // On a thread of its own with a large stack: the parser recurses
            // through nested objects, and Windows gives the main thread 1 MB.
            // An overflow would still only end this process, but a legitimate
            // deep file should read, not fail.
            Ok(_) => std::thread::Builder::new()
                .name("pdf-worker".into())
                .stack_size(64 * 1024 * 1024)
                .spawn(move || parse(&bytes))
                .map_err(|e| e.to_string())
                .and_then(|parser| parser.join().map_err(|_| "the parser panicked".into()))
                .unwrap_or_else(|why| Reply::Failed(format!("it could not be parsed ({why})"))),
            Err(e) => Reply::Failed(format!("the PDF could not be passed to its reader ({e})")),
        }
    };
    let mut out = std::io::stdout().lock();
    let written = serde_json::to_writer(&mut out, &reply).is_ok() && out.flush().is_ok();
    std::process::exit(if written { 0 } else { 1 });
}

#[cfg(feature = "pdf")]
fn parse(bytes: &[u8]) -> Reply {
    use pdf_inspector::{MarkdownOptions, PdfError, PdfOptions};

    let options = PdfOptions::new().markdown(MarkdownOptions {
        include_page_numbers: true,
        ..Default::default()
    });
    match pdf_inspector::process_pdf_mem_with_options(bytes, options) {
        Ok(result) => {
            let mut text = result.markdown.unwrap_or_default();
            let truncated = text.len() > MAX_TEXT_BYTES;
            if truncated {
                let mut cut = MAX_TEXT_BYTES;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
            }
            Reply::Text {
                pages: result.page_count,
                text,
                truncated,
                needs_ocr: result.pages_needing_ocr,
                encoding_issues: result.has_encoding_issues,
            }
        }
        Err(PdfError::Encrypted) => Reply::Encrypted,
        Err(PdfError::NotAPdf(_)) => Reply::NotAPdf,
        Err(e) => Reply::Failed(format!("it could not be parsed ({e})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_ranges_collapse_runs() {
        assert_eq!(page_ranges(&[9, 2, 5, 6, 10, 11, 2]), "2, 5-6, 9-11");
        assert_eq!(page_ranges(&[7]), "7");
    }

    #[test]
    fn a_page_without_a_text_layer_is_named_with_a_warning() {
        let note = note(12, false, &[3, 4, 5], false);
        assert!(note.starts_with("[Text extracted from a PDF (12 pages)."));
        assert!(note.contains("pages 3-5 are scanned or have"), "{note}");
        assert!(note.contains("Do not rely on figures"), "{note}");
        assert!(!super::note(1, false, &[], false).contains("Warning"));
    }

    /// A one-page PDF saying `text`, offsets and all.
    #[cfg(feature = "pdf")]
    fn tiny_pdf(text: &str) -> Vec<u8> {
        let stream = format!("BT /F1 24 Tf 72 720 Td ({text}) Tj ET");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
                .to_string(),
            format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[cfg(feature = "pdf")]
    #[test]
    fn the_worker_parses_text_and_names_what_it_cannot() {
        match parse(&tiny_pdf("Quarterly figures")) {
            Reply::Text { pages, text, .. } => {
                assert_eq!(pages, 1);
                assert!(text.contains("Quarterly figures"), "{text}");
            }
            _ => panic!("a valid PDF did not parse"),
        }
        assert!(matches!(parse(b"just some text"), Reply::NotAPdf));
        assert!(matches!(
            parse(b"%PDF-1.4\n garbage"),
            Reply::Failed(_) | Reply::NotAPdf
        ));
    }

    /// A stand-in worker: a shell script that ignores its input and answers
    /// with `reply` (or exits with `code`). The parent cannot tell it from the
    /// real executable, which is the point — this exercises the pipe, the
    /// deadline and the failure mapping without the parser.
    #[cfg(unix)]
    fn fake_worker(dir: &std::path::Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("worker.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_worker_reply_becomes_noted_text() {
        let dir = tempfile::tempdir().unwrap();
        let worker = fake_worker(
            dir.path(),
            r#"cat >/dev/null; printf '%s' '{"text":{"pages":2,"text":"hello\n<!-- Page 2 -->\nworld","truncated":false,"needs_ocr":[2],"encoding_issues":false}}'"#,
        );
        let out = extract_with(
            &worker,
            b"%PDF-1.4".to_vec(),
            &CancellationToken::new(),
            DEADLINE,
        )
        .await
        .unwrap();
        assert!(out.text.contains("<!-- Page 2 -->"));
        assert!(
            out.note.contains("page 2 is scanned or has"),
            "{}",
            out.note
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_crashing_worker_is_a_failed_read_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let worker = fake_worker(dir.path(), "kill -ABRT $$");
        let why = extract_with(
            &worker,
            b"%PDF".to_vec(),
            &CancellationToken::new(),
            DEADLINE,
        )
        .await
        .err()
        .unwrap();
        assert!(why.contains("PDF parser stopped"), "{why}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_stuck_worker_is_given_up_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let worker = fake_worker(dir.path(), "exec sleep 30");
        let started = std::time::Instant::now();
        let why = extract_with(
            &worker,
            b"%PDF".to_vec(),
            &CancellationToken::new(),
            Duration::from_millis(200),
        )
        .await
        .err()
        .unwrap();
        assert!(why.contains("did not finish"), "{why}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_stops_the_worker() {
        let dir = tempfile::tempdir().unwrap();
        let worker = fake_worker(dir.path(), "exec sleep 30");
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            trigger.cancel();
        });
        let why = extract_with(&worker, b"%PDF".to_vec(), &cancel, DEADLINE)
            .await
            .err()
            .unwrap();
        assert_eq!(why, "cancelled");
    }
}
