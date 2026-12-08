//! A nested shell call retains its receipt until the outer result policy returns.
use super::{err, ok, BashTool};
use crate::world::{Chunk, FileSystem, ShellDialect, SpawnOptions};
use atomcode_kernel::tool::{ToolContext, ToolResult};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub struct Batch {
    pub process: std::sync::Arc<OnceLock<std::sync::Arc<dyn crate::world::Process>>>,
    pub command: String,
    pub cwd: PathBuf,
    pub canonical_cwd: PathBuf,
    pub filesystem: std::sync::Arc<dyn FileSystem>,
    /// Complete, host-reviewed child environment.
    pub environment: Vec<(String, String)>,
    pub stdin: Option<Vec<u8>>,
    pub limit: Option<Duration>,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub can_publish_output: fn(&str) -> bool,
}

struct Review {
    args: Value,
    batch: Mutex<Option<Batch>>,
    receipt: Mutex<Option<Receipt>>,
}
tokio::task_local! {static REVIEW: Review;}

struct Receipt {
    digest: [u8; 32],
    value: Value,
    overflow: [Option<Vec<u8>>; 2],
}

/// Released files belong to one shadow journal. Drop its directory on retirement.
#[derive(Default)]
pub struct SpillFiles {
    directory: Mutex<Option<tempfile::TempDir>>,
    retired: std::sync::atomic::AtomicBool,
}

impl SpillFiles {
    pub fn retire(&self) {
        self.retired
            .store(true, std::sync::atomic::Ordering::Release);
        self.directory.lock().unwrap().take();
    }

    fn publish(&self, bytes: &[u8]) -> std::io::Result<PathBuf> {
        let mut directory = self.directory.lock().unwrap();
        if self.retired.load(std::sync::atomic::Ordering::Acquire) {
            return Err(std::io::Error::other("shadow retired"));
        }
        if directory.is_none() {
            let mut builder = tempfile::Builder::new();
            builder.prefix("atomcode-shell-");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            *directory = Some(builder.tempdir()?);
        }
        let mut file = tempfile::NamedTempFile::new_in(directory.as_ref().unwrap().path())?;
        file.write_all(bytes)?;
        let (_, path) = file.keep()?;
        Ok(path)
    }
}

pub async fn through_tool(
    args: Value,
    batch: Batch,
    id: &str,
    spills: Arc<SpillFiles>,
    operation: impl std::future::Future<Output = ToolResult>,
) -> Result<Value, String> {
    if args["command"].as_str() != Some(batch.command.as_str()) {
        return Err("Shell command differs from the reviewed request".into());
    }
    let review = Review {
        args,
        batch: Mutex::new(Some(batch)),
        receipt: Default::default(),
    };
    REVIEW
        .scope(review, async {
            let result = operation.await;
            let released = REVIEW.with(|review| {
                if let Some(receipt) = review.receipt.lock().unwrap().take() {
                    if result.call_id == id
                        && !result.is_error
                        && result.images.is_empty()
                        && receipt.digest
                            == <[u8; 32]>::from(Sha256::digest(result.content.as_bytes()))
                    {
                        return Ok(receipt);
                    }
                    return Err(
                        "Shell result withheld after execution; do not retry automatically"
                            .to_string(),
                    );
                }
                Err(if review.batch.lock().unwrap().is_some() {
                    "Shell request denied before execution"
                } else {
                    "Shell execution unconfirmed; do not retry automatically"
                }
                .to_string())
            })?;
            let mut value = released.value;
            for (name, bytes) in ["stdout", "stderr"].into_iter().zip(released.overflow) {
                if let Some(bytes) = bytes {
                    let spills = spills.clone();
                    match tokio::task::spawn_blocking(move || spills.publish(&bytes)).await {
                        Ok(Ok(path)) => value[name]["spillPath"] = json!(path),
                        _ => tracing::warn!("Could not publish reviewed shell output file"),
                    }
                }
            }
            Ok(value)
        })
        .await
}

const MAX_SPILL_BYTES: u64 = 64 * 1024 * 1024;

struct Tail {
    bytes: VecDeque<u8>,
    total: u64,
    cap: usize,
    overflow: Option<Vec<u8>>,
}
impl Tail {
    fn new(cap: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            total: 0,
            cap,
            overflow: None,
        }
    }
    fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len() as u64;
        if self.total > MAX_SPILL_BYTES {
            self.overflow = None;
        } else if self.total > self.cap as u64 {
            self.overflow
                .get_or_insert_with(|| self.bytes.iter().copied().collect())
                .extend_from_slice(bytes);
        }
        let keep = bytes.len().min(self.cap);
        let drop = self.bytes.len().saturating_sub(self.cap - keep);
        self.bytes.drain(..drop);
        self.bytes.extend(&bytes[bytes.len() - keep..]);
    }
    fn finish(mut self) -> (Value, Option<Vec<u8>>) {
        let bytes = self.bytes.make_contiguous();
        let mut receipt = json!({"text":String::from_utf8_lossy(bytes),"totalBytes":self.total});
        if std::str::from_utf8(bytes).is_err() {
            use base64::Engine;
            receipt["base64"] = json!(base64::engine::general_purpose::STANDARD.encode(bytes));
        }
        (receipt, self.overflow)
    }
}

/// Count the actual escaped JSON text without allocating a second copy of it.
#[derive(Default)]
struct Size(usize);

impl Write for Size {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn review_spill(stream: &mut Value, bytes: &mut Option<Vec<u8>>, remaining: &mut usize) {
    let Some(raw) = bytes.as_deref() else { return };
    let utf8 = String::from_utf8_lossy(raw);
    let binary = matches!(utf8, std::borrow::Cow::Owned(_));
    let mut size = Size::default();
    serde_json::to_writer(&mut size, &utf8).expect("counting bytes cannot fail");
    let required = size.0 + if binary { raw.len().div_ceil(3) * 4 } else { 0 };
    let Some(left) = remaining.checked_sub(required) else {
        // The optional file cannot be published without a complete review.
        *bytes = None;
        return;
    };
    *remaining = left;
    stream["fullText"] = Value::String(utf8.into_owned());
    if binary {
        use base64::Engine;
        stream["fullBase64"] = Value::String(base64::engine::general_purpose::STANDARD.encode(raw));
    }
}

pub(super) async fn execute(tool: &BashTool, args: &str, ctx: &ToolContext) -> Option<ToolResult> {
    let batch = REVIEW
        .try_with(|review| {
            if serde_json::from_str::<Value>(args).ok().as_ref() != Some(&review.args) {
                return None;
            }
            review.batch.lock().unwrap().take()
        })
        .ok()?;
    let Some(batch) = batch else {
        return Some(err("Shell arguments changed or authorization consumed"));
    };
    if tool.world.dialect() != ShellDialect::Bash
        || ctx.working_dir != batch.cwd
        || batch
            .filesystem
            .canonicalize(&ctx.working_dir)
            .await
            .ok()
            .as_ref()
            != Some(&batch.canonical_cwd)
        || ctx.cancel.is_cancelled()
    {
        return Some(err(
            "Reviewed shell, working directory or request is no longer available",
        ));
    }
    let options = SpawnOptions {
        cwd: Some(batch.canonical_cwd),
        env: batch.environment,
    };
    let process = match tool
        .world
        .spawn_batch(&batch.command, &options, batch.stdin)
        .await
    {
        Ok(child) => child,
        Err(_) => return Some(err("Batch shell could not start")),
    };
    let _ = batch.process.set(process.clone());
    let mut stdout = Tail::new(batch.stdout_bytes);
    let mut stderr = Tail::new(batch.stderr_bytes);
    let mut accept = |chunk| {
        use crate::dsh::{try_publish_shell_tail, ShellStream};
        let (stream, tail, bytes) = match chunk {
            Chunk::Stdout(bytes) => (ShellStream::Stdout, &mut stdout, bytes),
            Chunk::Stderr(bytes) => (ShellStream::Stderr, &mut stderr, bytes),
        };
        tail.push(&bytes);
        if !ctx.cancel.is_cancelled()
            && ctx
                .progress
                .source_id()
                .is_some_and(batch.can_publish_output)
        {
            try_publish_shell_tail(stream, tail.total, tail.bytes.make_contiguous());
        }
    };
    let (exit, timed_out, aborted) = tokio::select! {
        biased;
        _ = ctx.cancel.cancelled() => {
            (process.cancel_batch().await,false,true)
        }
        result = process.stream_within(batch.limit, &mut accept) => match result {
            Ok(Some(exit)) => (Ok(exit),false,false),
            Ok(None) => {
                (process.cancel_batch().await,true,false)
            }
            Err(reason) => { process.kill().await; (Err(reason),false,false) }
        },
    };
    let Ok(exit) = exit else {
        return Some(err("Shell exit status unconfirmed"));
    };
    let (stdout, full_stdout) = stdout.finish();
    let (stderr, full_stderr) = stderr.finish();
    let value = json!({"stdout":stdout,"stderr":stderr,"exitCode":exit.code,
        "signalNumber":exit.signal,"timedOut":timed_out,"aborted":aborted});
    let mut overflow = [full_stdout, full_stderr];
    let mut preview = value.clone();
    // Keep escaped or binary data from expanding an otherwise bounded pair
    // of streams into a multi-hundred-MiB nested policy frame.
    let mut remaining = MAX_SPILL_BYTES as usize;
    for (name, bytes) in ["stdout", "stderr"].into_iter().zip(&mut overflow) {
        review_spill(&mut preview[name], bytes, &mut remaining);
    }
    let preview = preview.to_string();
    let digest = Sha256::digest(preview.as_bytes()).into();
    REVIEW.with(|r| {
        *r.receipt.lock().unwrap() = Some(Receipt {
            digest,
            value,
            overflow,
        })
    });
    Some(ok(preview))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_unreviewable_file_is_withdrawn_without_disturbing_the_tail() {
        let mut tail = json!({"text":"end"});
        let mut raw = Some(b"\0\0end".to_vec());
        review_spill(&mut tail, &mut raw, &mut 10);
        assert!(raw.is_none());
        assert_eq!(tail, json!({"text":"end"}));
    }

    #[test]
    fn overflow_preserves_prior_chunks_and_discards_the_file_after_the_limit() {
        let mut stream = Tail::new(3);
        stream.push(b"ab");
        assert!(stream.overflow.is_none());
        stream.push(b"cdef");
        stream.push(b"g");
        assert_eq!(stream.overflow.as_deref(), Some(b"abcdefg".as_slice()));
        // Feed the real limit in chunks, as the process pumps do.
        let chunk = vec![b'x'; 65536];
        for _ in 0..MAX_SPILL_BYTES / 65536 {
            stream.push(&chunk);
        }
        stream.push(b"end");
        let (tail, full) = stream.finish();
        assert!(full.is_none());
        assert_eq!(tail["totalBytes"], MAX_SPILL_BYTES + 10);
        assert_eq!(tail["text"], "end");
    }
}
