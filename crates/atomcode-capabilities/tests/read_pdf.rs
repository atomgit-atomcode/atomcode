//! `read_file` on a PDF, through a registered worker.
//!
//! Its own test binary because the worker is registered once per process: the
//! other suites keep the unregistered behaviour (PDF read as binary) that an
//! embedder without a worker gets. The worker here is a shell script standing
//! in for the host executable, so this exercises `read_file`'s wiring —
//! registration, the description, the note, paging, failure — not the parser.
#![cfg(all(feature = "tools", unix))]

use atomcode_capabilities::tools::{pdf, ReadFileTool};
use atomcode_kernel::tool::{Tool, ToolContext};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tokio_util::sync::CancellationToken;

fn context(root: &Path) -> ToolContext {
    ToolContext {
        working_dir: root.into(),
        cancel: CancellationToken::new(),
        progress: Default::default(),
        requester: None,
    }
}

/// Answers with two pages of text, or dies when the "PDF" asks it to.
const WORKER: &str = r##"#!/bin/sh
[ "$ATOMCODE_INTERNAL_PDF_WORKER" = 1 ] || exit 3
input=$(cat)
case "$input" in
  *CRASH*) kill -SEGV $$ ;;
esac
printf '%s' '{"text":{"pages":2,"text":"# Title\n\nfirst page\n\n<!-- Page 2 -->\n\nsecond page","truncated":false,"needs_ocr":[],"encoding_issues":false}}'
"##;

#[tokio::test]
async fn a_pdf_reads_as_noted_text_and_a_crashing_parser_is_only_a_failed_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let worker = root.join("worker.sh");
    std::fs::write(&worker, WORKER).unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
    pdf::register_worker(worker);

    let tool = ReadFileTool::new(false);
    assert!(
        tool.description().contains(".pdf"),
        "{}",
        tool.description()
    );

    std::fs::write(root.join("spec.PDF"), b"%PDF-1.7\n\0\x01binary").unwrap();
    let read = tool
        .execute(r#"{"file_path":"spec.PDF"}"#, &context(root))
        .await;
    assert!(!read.is_error, "{}", read.content);
    assert!(
        read.content
            .starts_with("[Text extracted from a PDF (2 pages)."),
        "{}",
        read.content
    );
    assert!(read.content.contains("1\t# Title"), "{}", read.content);
    assert!(read.content.contains("\tsecond page"), "{}", read.content);

    let page = tool
        .execute(
            r#"{"file_path":"spec.PDF","offset":5,"limit":3}"#,
            &context(root),
        )
        .await;
    assert!(
        page.content.starts_with("[Text extracted"),
        "{}",
        page.content
    );
    assert!(
        page.content.contains("5\t<!-- Page 2 -->"),
        "{}",
        page.content
    );

    std::fs::write(root.join("bad.pdf"), b"%PDF-1.7 CRASH").unwrap();
    let bad = tool
        .execute(r#"{"file_path":"bad.pdf"}"#, &context(root))
        .await;
    assert!(
        bad.content
            .starts_with("Could not extract text from bad.pdf: the PDF parser stopped"),
        "{}",
        bad.content
    );
    assert!(bad.content.contains("pdftotext"), "{}", bad.content);
}
