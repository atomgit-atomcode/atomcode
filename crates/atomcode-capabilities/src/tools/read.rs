//! `read_file` — read a file (or list a directory) with line numbers and optional
//! slicing. Non-destructive ⇒ always `Safe`. Neutral core ported from the production
//! reader, minus the coding enrichments (semantic skeleton, read_cache, file_store).

#[cfg(feature = "dsh")]
pub mod byte_request;

use super::{err, looks_binary, not_found_hint, ok, ok_with_images, resolve_path};
use async_trait::async_trait;
use atomcode_kernel::message::ImageContent;
use atomcode_kernel::tool::{Tool, ToolContext, ToolResult};
use base64::Engine;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::world::FileSystem;

/// Hard safety ceiling for the current in-memory decoder. Default pagination
/// controls model-visible output, but decoding still needs the complete file for
/// UTF-8/GB18030 detection and codeintel. Refuse pathological inputs uniformly,
/// including callers that supplied an offset/limit.
pub(crate) const MAX_IN_MEMORY_BYTES: u64 = 64 * 1024 * 1024;
/// Default page size when the caller omits `limit`. Sized SO THE 50 KiB byte budget
/// (`MAX_READ_OUTPUT_BYTES`) — not the line count — is what usually bounds a page: a
/// default read returns a substantial window in ONE call instead of truncating early at a
/// small line cap and forcing pagination round-trips (each re-sends the whole context).
/// Large CODE files read bare still return a symbol skeleton first (`SKELETON_THRESHOLD`),
/// so this mainly governs offset reads and large non-code files (logs / JSON). Aligned to
/// the ~1.5–3k peer baseline (opencode 2000 / oh-my-pi 3000).
const DEFAULT_READ_LIMIT: usize = 1500;
/// Per-call output budget for a read. `read_file` is EXEMPT from the artifact
/// head/tail truncation middleware (`ArtifactMiddleware`), so THIS budget — not the
/// 16 KiB artifact threshold — is what bounds a read, and it may exceed that threshold
/// while keeping full line-based pagination intact. Sized to the ~50 KiB peer baseline
/// (opencode/oh-my-pi) so a normal window — a symbol, or the default page —
/// comes back in ONE call instead of forcing pagination round-trips, each of which
/// re-sends the whole growing context for nothing. Pathologically long single lines are
/// still capped by `MAX_LINE_LEN`.
const MAX_READ_OUTPUT_BYTES: usize = 50 * 1024;
/// Per-line display cap (very long minified lines are truncated with a marker).
const MAX_LINE_LEN: usize = 2000;
/// Above this line count, an un-sliced read of a CODE file returns a symbol skeleton
/// (when the `codeintel` capability is enabled) instead of the full dump.
#[cfg(feature = "codeintel")]
const SKELETON_THRESHOLD: usize = 300;

/// `vision` = the active model can SEE images. When true, reading an image file
/// returns the picture itself (base64) for the model instead of the "binary,
/// cannot display" text dead-end. The capability is decided at the coding layer
/// and passed in as a plain flag — this crate stays model-agnostic (and core-free).
/// Default `false` (text-only).
pub struct ReadFileTool {
    vision: bool,
    world: Arc<dyn crate::world::FileSystem>,
}

impl Default for ReadFileTool {
    fn default() -> Self {
        Self::new(false)
    }
}

impl ReadFileTool {
    pub fn new(vision: bool) -> Self {
        Self {
            vision,
            world: Arc::new(crate::world::LocalFs::unfenced()),
        }
    }

    /// Check that a structured read will execute in the caller's filesystem.
    #[cfg(feature = "dsh")]
    pub fn uses_world(&self, world: &Arc<dyn crate::world::FileSystem>) -> bool {
        Arc::ptr_eq(&self.world, world)
    }

    /// Read through `world` instead of the local disk.
    pub fn with_world(vision: bool, world: Arc<dyn crate::world::FileSystem>) -> Self {
        Self { vision, world }
    }
}

fn continuation_footer(
    file_path: &str,
    start: usize,
    end: usize,
    total: usize,
    page_limit: usize,
) -> String {
    let continuation = json!({
        "file_path": file_path,
        "limit": page_limit,
        "offset": end + 1,
    });
    let detailed = format!(
        "[Showing lines {start}-{end} of {total}. Continue with read_file({continuation})]"
    );
    // Reserve enough room for the one line we always return, even when it is a
    // maximum-length four-byte UTF-8 line. This keeps the total budget real,
    // rather than only bounding the body in ordinary short-path cases.
    let detailed_footer_budget = MAX_READ_OUTPUT_BYTES
        .saturating_sub(MAX_LINE_LEN.saturating_mul(4))
        .saturating_sub(128);
    if detailed.len() <= detailed_footer_budget {
        detailed
    } else {
        format!(
            "[Showing lines {start}-{end} of {total}. Continue reading the same file with offset={} and limit={page_limit}.]",
            end + 1
        )
    }
}

/// A window says the number of its first line and of every line this divides. A
/// number on each was an eighth of what a read sent to the model, and what a number
/// is for, where to read on and what to cite, a count from the last one gives too.
const NUMBER_EVERY: usize = 10;

/// Render line `n` (1-based) of the window that starts at `start` for the model:
/// `<n>\t<content>\n` where it is numbered (see [`NUMBER_EVERY`]), `<content>\n`
/// elsewhere, truncating a pathologically long line to `MAX_LINE_LEN` chars. Shared by
/// the single-range and multi-range paths so both number and truncate identically.
fn render_line(start: usize, n: usize, line: &str) -> String {
    render_line_with(start, n, line, false)
}

/// [`render_line`], with `truncated` forcing the marker even when the captured
/// prefix is shorter than `MAX_LINE_LEN` — the streaming reader drops the rest of
/// a giant line before it can count the full length.
fn render_line_with(start: usize, n: usize, line: &str, truncated: bool) -> String {
    // Text that itself opens like a number would be read as one.
    let looks_numbered = || {
        let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
        rest.len() < line.len() && rest.starts_with('\t')
    };
    let number = if n == start || n.is_multiple_of(NUMBER_EVERY) || looks_numbered() {
        format!("{n}\t")
    } else {
        String::new()
    };
    if truncated || line.chars().count() > MAX_LINE_LEN {
        let head: String = line.chars().take(MAX_LINE_LEN).collect();
        format!("{number}{head}... (line truncated to {MAX_LINE_LEN} chars)\n")
    } else {
        format!("{number}{line}\n")
    }
}

/// Fill one page from already rendered lines under `MAX_READ_OUTPUT_BYTES`.
///
/// The in-memory and streaming readers share this loop, so both stop on the
/// exact same line. The footer is measured with the real `total`, never an
/// estimate, so a window at the budget boundary renders identically on both
/// paths. Returns the body and the last 1-based line index included.
fn render_page(
    file_path: &str,
    rendered: impl Iterator<Item = String>,
    start: usize,
    page_limit: usize,
    total: usize,
) -> (String, usize) {
    let start_idx = start - 1;
    let mut out = String::new();
    let mut end_idx = start_idx;
    for (i, rendered) in rendered.enumerate() {
        let candidate_end = start_idx + i + 1;
        let footer_len = if candidate_end < total {
            continuation_footer(file_path, start, candidate_end, total, page_limit).len()
        } else if start > 1 {
            format!("[Showing lines {start}-{candidate_end} of {total} (end)]").len()
        } else {
            0
        };
        if !out.is_empty()
            && out
                .len()
                .saturating_add(rendered.len())
                .saturating_add(footer_len)
                > MAX_READ_OUTPUT_BYTES
        {
            break;
        }
        out.push_str(&rendered);
        end_idx = candidate_end;
    }
    (out, end_idx)
}

/// `head` and then `lines`, as many as `MAX_READ_OUTPUT_BYTES` holds. What was left out
/// is counted and `rest` says how to reach it: a directory of generated files, and the
/// outline of a bundled script, are megabytes of names.
fn bounded_listing(head: String, lines: &[String], what: &str, rest: &str) -> String {
    const NOTE_RESERVE: usize = 200;
    let mut out = head;
    for (shown, line) in lines.iter().enumerate() {
        if out.len() + line.len() + 1 > MAX_READ_OUTPUT_BYTES - NOTE_RESERVE {
            out.push_str(&format!(
                "\n[{shown} of {} {what} shown. {rest}.]",
                lines.len()
            ));
            break;
        }
        out.push('\n');
        out.push_str(line);
    }
    out
}

/// Read several disjoint line windows in ONE call — collapses what would otherwise be
/// N sequential paginated reads. Ranges render in the order given (no merge/dedup: the
/// caller asked for exactly these), each under a `[Lines a-b]` header, ALL sharing the
/// single `MAX_READ_OUTPUT_BYTES` budget so the combined result stays as bounded as a
/// normal page (keeps the per-turn output small — important for prompt-cache/cold-start).
/// When the budget runs out, the still-unshown ranges are reported so the model can
/// re-request them.
fn render_multi_range(file_path: &str, text: &str, total: usize, ranges: &[RangeArg]) -> String {
    // Keep content under a cap that reserves room for the trailing "budget reached" line,
    // and the one that names a cut window, so the whole result (content + summary) stays
    // within MAX_READ_OUTPUT_BYTES.
    const SUMMARY_RESERVE: usize = 320;
    let content_cap = MAX_READ_OUTPUT_BYTES.saturating_sub(SUMMARY_RESERVE);

    let lines: Vec<&str> = text.lines().collect();
    let mut out = format!("[Multi-range read of {file_path} ({total} lines total).]\n");
    let mut shown = 0usize;
    let mut budget_hit = false;
    for r in ranges {
        let start = r.offset.unwrap_or(1).max(1);
        let start_idx = start - 1;
        if start_idx >= total {
            out.push_str(&format!(
                "\n[Lines {start}-… : beyond end of file ({total} lines total)]\n"
            ));
            shown += 1;
            continue;
        }
        let limit = r.limit.unwrap_or(DEFAULT_READ_LIMIT).max(1);
        let end_idx = start_idx.saturating_add(limit).min(total);
        let header = |last: usize| format!("\n[Lines {start}-{last}]\n");
        let room = content_cap.saturating_sub(out.len() + header(end_idx).len());

        // Build the window body first; commit header + body together only if at least one
        // line fits, so the budget never leaves a bare header with no content behind (and a
        // content-less window is never counted as "shown").
        let mut body = String::new();
        let mut last = start_idx;
        for (i, line) in lines.iter().enumerate().take(end_idx).skip(start_idx) {
            let rendered = render_line(start, i + 1, line);
            if body.len() + rendered.len() > room {
                budget_hit = true;
                break;
            }
            body.push_str(&rendered);
            last = i + 1;
        }
        if body.is_empty() {
            // Not even the first line fit → report overflow instead of an empty section.
            budget_hit = true;
            break;
        }
        out.push_str(&header(last));
        out.push_str(&body);
        shown += 1;
        if budget_hit {
            out.push_str(&format!(
                "\n[Cut at the output limit: lines {}-{end_idx} of this range are not shown. \
                 Continue with offset={}.]\n",
                last + 1,
                last + 1
            ));
            break;
        }
    }
    if budget_hit && shown < ranges.len() {
        out.push_str(&format!(
            "\n[Output budget reached; {shown} of {} ranges shown. Re-request the remaining ranges.]\n",
            ranges.len()
        ));
    }
    out
}

/// Above this size, a read that names a window (`offset`/`limit`) streams through
/// the world instead of loading the whole file. Below it the in-memory decoder is
/// already cheap and keeps the encoding fallback simple.
const WINDOW_STREAM_THRESHOLD_BYTES: u64 = 1024 * 1024;
/// Bytes fetched per `read_at` call on the streaming path. Large enough that a
/// 64 MiB file is a few hundred calls, small enough to bound the buffer.
const STREAM_CHUNK_BYTES: usize = 256 * 1024;
/// Longest prefix kept for one line while streaming. The renderer only shows
/// `MAX_LINE_LEN` characters, so four bytes per character is enough to tell a
/// truncated line from a complete one.
const MAX_LINE_BYTES: usize = MAX_LINE_LEN * 4;

/// One streamed read's answer.
enum StreamedPage {
    /// The requested window, rendered exactly like the in-memory path.
    Text(String),
    /// The file starts with binary bytes. The caller decides between the image
    /// path (which needs the whole file) and the text recovery hint.
    Binary,
    /// A line was not UTF-8. The caller falls back to the in-memory decoder so
    /// GB18030 and the other legacy encodings keep working.
    NotUtf8,
    /// The caller cancelled the scan.
    Cancelled,
}

enum StreamLineError {
    NotUtf8,
    Cancelled,
    Io(String),
}

/// Reads one line at a time from a world that supports random reads. Memory stays
/// bounded by `STREAM_CHUNK_BYTES` + `MAX_LINE_BYTES`: a line longer than
/// `MAX_LINE_BYTES` is cut there and the rest is dropped up to its newline.
struct LineScanner<'a> {
    world: &'a dyn FileSystem,
    path: &'a std::path::Path,
    cancel: &'a CancellationToken,
    byte_offset: u64,
    eof: bool,
    buffer: Vec<u8>,
    /// Where the unread bytes of `buffer` begin. A line is taken by moving this
    /// forward; the consumed prefix is dropped once per refill. Draining the
    /// buffer per line would shift the rest of the chunk every time, which is
    /// quadratic in the chunk and made a short-line log hundreds of times slower
    /// than reading it whole.
    start: usize,
    /// The current line already exceeded `MAX_LINE_BYTES`; drop bytes until its
    /// terminating newline so one giant line cannot grow the buffer.
    discarding: bool,
    line_no: usize,
}

impl<'a> LineScanner<'a> {
    fn new(
        world: &'a dyn FileSystem,
        path: &'a std::path::Path,
        cancel: &'a CancellationToken,
    ) -> Self {
        Self {
            world,
            path,
            cancel,
            byte_offset: 0,
            eof: false,
            buffer: Vec::new(),
            start: 0,
            discarding: false,
            line_no: 0,
        }
    }

    /// Next physical line, with `str::lines()` semantics: `\n` split, a trailing
    /// `\r` removed, and a final unterminated line included. `None` at EOF.
    async fn next_line(&mut self) -> Result<Option<(usize, String, bool)>, StreamLineError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(StreamLineError::Cancelled);
            }
            let unread = &self.buffer[self.start..];
            if let Some(position) = unread.iter().position(|byte| *byte == b'\n') {
                let mut line = &unread[..position];
                if line.last() == Some(&b'\r') {
                    line = &line[..line.len() - 1];
                }
                let line = line.to_vec();
                self.start += position + 1;
                let truncated = self.discarding;
                self.discarding = false;
                self.line_no += 1;
                return self.decode(line, truncated).map(Some);
            }

            // No newline yet: keep only the pending line, capped, before
            // reading more.
            self.buffer.drain(..self.start);
            self.start = 0;
            if self.buffer.len() > MAX_LINE_BYTES {
                self.buffer.truncate(MAX_LINE_BYTES);
                self.discarding = true;
            }

            if self.eof {
                if self.buffer.is_empty() && !self.discarding {
                    return Ok(None);
                }
                let line = std::mem::take(&mut self.buffer);
                let truncated = self.discarding;
                self.discarding = false;
                self.line_no += 1;
                return self.decode(line, truncated).map(Some);
            }

            let chunk = self
                .world
                .read_at(self.path, self.byte_offset, STREAM_CHUNK_BYTES)
                .await
                .map_err(|error| StreamLineError::Io(error.to_string()))?;
            if chunk.is_empty() {
                self.eof = true;
                continue;
            }
            self.byte_offset = self
                .byte_offset
                .saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));

            if self.discarding {
                if let Some(position) = chunk.iter().position(|byte| *byte == b'\n') {
                    // End the dropped line here, and keep the bytes after the
                    // newline for the next one.
                    self.buffer.push(b'\n');
                    self.buffer.extend_from_slice(&chunk[position + 1..]);
                }
            } else {
                self.buffer.extend_from_slice(&chunk);
            }
        }
    }

    fn decode(
        &self,
        line: Vec<u8>,
        truncated: bool,
    ) -> Result<(usize, String, bool), StreamLineError> {
        match String::from_utf8(line) {
            Ok(text) => Ok((self.line_no, text, truncated)),
            // A truncated line may be cut in the middle of a multi-byte
            // character. `error_len() == None` says exactly that: every byte
            // before the cut is valid, and only the final character is
            // incomplete. Keep the valid prefix; the marker already says the
            // rest was dropped.
            //
            // `Some(_)` is a different failure. The line itself is not UTF-8
            // (GBK, binary bytes) somewhere before the cut. Returning its ASCII
            // prefix would hide that from the caller and skip the whole-file
            // legacy decoder. Report `NotUtf8` instead.
            Err(error) if truncated && error.utf8_error().error_len().is_none() => {
                let valid = error.utf8_error().valid_up_to();
                let bytes = error.into_bytes();
                Ok((
                    self.line_no,
                    String::from_utf8_lossy(&bytes[..valid]).into_owned(),
                    true,
                ))
            }
            Err(_) => Err(StreamLineError::NotUtf8),
        }
    }
}

/// Stream one `offset`/`limit` window without loading the file into memory.
async fn stream_single_window(
    world: &dyn FileSystem,
    path: &std::path::Path,
    display_path: &str,
    offset: usize,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<StreamedPage, String> {
    // Binary sniff first: only the first 8 KiB is needed, and a binary file
    // must not be scanned as text.
    let prefix = world
        .read_at(path, 0, 8192)
        .await
        .map_err(|error| error.to_string())?;
    if looks_binary(&prefix) {
        return Ok(StreamedPage::Binary);
    }

    let start = offset.max(1);
    let start_idx = start - 1;
    let page_limit = limit.max(1);
    let requested_end_idx = start_idx.saturating_add(page_limit);

    let mut scanner = LineScanner::new(world, path, cancel);
    let mut total = 0usize;
    // Render the window while scanning. `total` is unknown until EOF, so the
    // budget decision waits for the end and uses the exact footer. Keep enough
    // lines for that decision (the accepted body plus the first line it would
    // reject), then stop rendering but keep counting lines for the footer.
    let collect_limit = MAX_READ_OUTPUT_BYTES
        .saturating_add(MAX_LINE_BYTES)
        .saturating_add(128);
    let mut rendered = Vec::new();
    let mut rendered_bytes = 0usize;

    loop {
        let next = match scanner.next_line().await {
            Ok(next) => next,
            Err(StreamLineError::NotUtf8) => return Ok(StreamedPage::NotUtf8),
            Err(StreamLineError::Cancelled) => return Ok(StreamedPage::Cancelled),
            Err(StreamLineError::Io(error)) => return Err(error),
        };
        let Some((line_no, text, truncated)) = next else {
            break;
        };
        total = line_no;
        let index = line_no - 1;
        if index < start_idx || index >= requested_end_idx || rendered_bytes > collect_limit {
            continue;
        }

        let line = render_line_with(start, line_no, &text, truncated);
        rendered_bytes = rendered_bytes.saturating_add(line.len());
        rendered.push(line);
    }

    if start_idx >= total {
        return Ok(StreamedPage::Text(format!(
            "[no lines in requested range (start={start}, total={total})]"
        )));
    }
    let (mut out, end_idx) =
        render_page(display_path, rendered.into_iter(), start, page_limit, total);
    if end_idx < total {
        out.push_str(&continuation_footer(
            display_path,
            start,
            end_idx,
            total,
            page_limit,
        ));
    } else if start > 1 {
        out.push_str(&format!(
            "[Showing lines {start}-{end_idx} of {total} (end)]"
        ));
    }
    Ok(StreamedPage::Text(out))
}

/// Cap on an image read back to a vision model: base64 inflates ~33% and every image
/// costs ~1600 tokens, so refuse an oversized one (it would blow the result-size cap /
/// context) and fall back to the binary-text hint. Generous enough for book covers,
/// screenshots, diagrams (the real use cases).
const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024;

/// MIME type for an image file by extension, or `None` if not a recognized raster image.
/// Gates which binaries `read_file` hands to a vision model — only true images, never a
/// PDF / archive / executable (those keep the text recovery hint). The set matches what
/// the providers actually accept AND the user-paste path (png/jpg/jpeg/gif/webp); BMP is
/// deliberately EXCLUDED — neither the OpenAI nor Anthropic vision wire format accepts it,
/// so handing one over would be a hard gateway rejection, strictly worse than the
/// binary-text dead-end it would replace.
fn image_media_type(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// One window in a multi-range read. Same lenient numeric handling as the top-level
/// `offset`/`limit` (weak models emit `"10"` / `10.0`).
#[derive(Deserialize)]
struct RangeArg {
    #[serde(default, deserialize_with = "lenient_usize")]
    offset: Option<usize>,
    #[serde(default, deserialize_with = "lenient_usize")]
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct Args {
    file_path: String,
    #[serde(default, deserialize_with = "lenient_usize")]
    offset: Option<usize>,
    #[serde(default, deserialize_with = "lenient_usize")]
    limit: Option<usize>,
    /// Optional multiple windows in one call; when present and non-empty it takes
    /// precedence over `offset`/`limit` and over the large-file skeleton.
    #[serde(default)]
    ranges: Option<Vec<RangeArg>>,
}

/// Deserialize a usize that weak models may send as a float or a string (`50`, `"50"`,
/// `50.0`, `"50.0"`) instead of an integer. Absent / null / empty → `None`.
/// Shared with `grep` (max_results/context) — keep this the single source.
pub(crate) fn lenient_usize<'de, D>(d: D) -> Result<Option<usize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Num {
        U(u64),
        F(f64),
        S(String),
    }
    // Be lenient about the representation, not the value: weak models commonly
    // emit `50.0`/`"50.0"` for an integer field, but a true fraction has no
    // unambiguous offset/limit meaning. Reject invalid and out-of-range values
    // instead of letting Rust's float cast silently truncate or saturate them.
    fn checked(f: f64) -> Result<usize, &'static str> {
        // Near the IEEE-754 safe-integer edge, the serde_json + untagged path
        // can already map adjacent decimal spellings to the same f64. Keep a
        // conservative guard below that edge; callers can still send an exact
        // JSON integer or integer string, both handled without f64.
        const FLOAT_INTEGER_EXACT_LIMIT: f64 = 4_503_599_627_370_496.0; // 2^52
        if !f.is_finite() || f < 0.0 {
            return Err("negative or non-finite value not allowed");
        }
        if f.fract() != 0.0 {
            return Err("fractional value not allowed");
        }
        if f >= FLOAT_INTEGER_EXACT_LIMIT {
            return Err("floating-point integer exceeds exact range");
        }
        let n = f as u128;
        usize::try_from(n).map_err(|_| "value exceeds usize range")
    }
    Ok(match Option::<Num>::deserialize(d)? {
        None => None,
        Some(Num::U(n)) => Some(
            usize::try_from(n)
                .map_err(|_| serde::de::Error::custom("value exceeds usize range"))?,
        ),
        Some(Num::F(f)) => Some(checked(f).map_err(serde::de::Error::custom)?),
        Some(Num::S(s)) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else if let Ok(n) = t.parse::<usize>() {
                Some(n)
            } else {
                let f = t.parse::<f64>().map_err(serde::de::Error::custom)?;
                Some(checked(f).map_err(serde::de::Error::custom)?)
            }
        }
    })
}

macro_rules! read_file_description {
    ($documents:literal, $image_guidance:literal) => {
        concat!(
            "Read a file, up to 1500 lines or about 50 KiB; continue from the offset it shows. \
             The first line and every tenth carry their number (`<n>\\t<content>`), the others \
             are the file's text as it is. Read a window with `offset`/`limit`, \
             several in one call with `ranges`; avoid many small overlapping reads. A directory \
             is listed. ",
            $documents,
            " ",
            $image_guidance
        )
    };
}

impl ReadFileTool {
    /// What the model is told about a file with nothing to show as text. A
    /// picture is named as one: called an unknown binary, the model could only
    /// guess, and the person never learned that another model would have seen it.
    fn undisplayable(&self, path: &std::path::Path, shown: &str, len: u64) -> String {
        if image_media_type(path).is_none() {
            return format!(
                "Binary file ({len} bytes), cannot display as text.{}",
                binary_recovery_hint(path, shown)
            );
        }
        if self.vision {
            return format!(
                "Image file ({len} bytes), too large to view: the limit is {} MiB. Nothing of \
                 the picture was read, so do not guess what it shows. Make a smaller copy and \
                 read that, or ask the user for one.",
                MAX_IMAGE_BYTES / (1024 * 1024)
            );
        }
        format!(
            "Image file ({len} bytes), not shown: the current model cannot view images. Nothing \
             of the picture was read, so do not guess what it shows. Unless another available \
             tool can read images, tell the user that this model cannot see the picture and that \
             switching to one that accepts image input will let you look at it."
        )
    }
}

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }
    fn description(&self) -> &str {
        // Whether PDFs are promised is a fact about the process (see
        // `tools::pdf`), settled before any tool is built, so the description
        // is as stable as the vision flag.
        macro_rules! by_vision {
            ($documents:literal) => {
                if self.vision {
                    read_file_description!(
                        $documents,
                        "You can see images: whenever a relevant JPG, JPEG, PNG, GIF, or WebP \
                         path is present, proactively call this tool to inspect it. The image \
                         is returned as visual content."
                    )
                } else {
                    read_file_description!(
                        $documents,
                        "It cannot display images."
                    )
                }
            };
        }
        if super::pdf::available() {
            by_vision!("Word, Excel, PowerPoint and PDF come back as text.")
        } else {
            by_vision!("Word, Excel and PowerPoint come back as text.")
        }
    }
    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": { "type": "string" },
                "offset": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Start line"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "default": DEFAULT_READ_LIMIT,
                    "description": "Lines"
                },
                "ranges": {
                    "type": "array",
                    "description": "Windows to read in ONE call; takes precedence over offset/limit",
                    "items": {
                        "type": "object",
                        "properties": {
                            "offset": { "type": "integer", "minimum": 1 },
                            "limit": { "type": "integer", "minimum": 1 }
                        },
                        "required": ["offset"]
                    }
                }
            },
            "required": ["file_path"]
        })
    }
    /// No side effects — a pure read. Makes it `parallel_safe` (concurrent
    /// execution) and allowed in plan mode.
    fn read_only_hint(&self) -> bool {
        true
    }
    /// Self-capped at `MAX_READ_OUTPUT_BYTES` with 1-based line numbers and offset/limit
    /// pagination — the artifact head/tail middleware must pass it through WHOLE, or the
    /// line numbering breaks. This is why the read budget may exceed the artifact threshold.
    fn self_bounds_output(&self) -> bool {
        true
    }
    // read is non-destructive → risk() defaults to Safe.
    async fn execute(&self, args: &str, ctx: &ToolContext) -> ToolResult {
        #[cfg(feature = "dsh")]
        if let Some(result) = byte_request::execute(self.world.as_ref(), args).await {
            return result;
        }
        let a: Args = match serde_json::from_str(args) {
            Ok(a) => a,
            Err(e) => {
                return err(format!(
                    "read_file: invalid arguments: {e}. Expected {{\"file_path\": \"<path>\"}}."
                ))
            }
        };
        // Only enforce the top-level `limit` when it actually governs the read — a
        // multi-range request ignores top-level offset/limit (per-window limits are
        // coerced to ≥1 in render_multi_range), so it must not be rejected here.
        let has_ranges = a.ranges.as_deref().is_some_and(|r| !r.is_empty());
        if !has_ranges && a.limit == Some(0) {
            return err("read_file: `limit` must be at least 1.");
        }
        let path = resolve_path(&a.file_path, &ctx.working_dir);

        let meta = match self.world.info(&path).await {
            Ok(m) if m.exists => m,
            // A refusal is not an absence. Telling the model "no such file"
            // when the world actually denied it sends it looking for a path
            // that is right there — and hides the one fact it needs, which is
            // that this world will not serve it.
            Err(e) => return err(format!("read_file: {e}")),
            _ => {
                return err(format!(
                    "Error: no such file: {} (resolved to {}){}",
                    a.file_path,
                    crate::pathnorm::to_display(&path),
                    not_found_hint(&path, &ctx.working_dir).await
                ))
            }
        };

        if meta.is_dir {
            // One that may not be listed is not an empty one.
            let listed = match self.world.list(&path).await {
                Ok(listed) => listed,
                Err(error) => return err(format!("read_file: {error}")),
            };
            let mut entries: Vec<String> = listed
                .iter()
                .map(|e| {
                    let name = e.path.file_name().unwrap_or_default().to_string_lossy();
                    format!("{name}{}", if e.is_dir { "/" } else { "" })
                })
                .collect();
            entries.sort();
            return ok(bounded_listing(
                format!(
                    "[NOTE: {} is a directory. Its contents:]",
                    crate::pathnorm::to_display(&path)
                ),
                &entries,
                "entries",
                "Use glob with a pattern to find the rest",
            ));
        }

        if meta.len > MAX_IN_MEMORY_BYTES {
            return err(format!(
                "File too large for read_file's in-memory decoder: {} bytes ({:.1} MB; \
                 limit is {:.0} MB). Use grep/list_symbols to locate the relevant content \
                 first; ONLY for a file this oversized is `bash sed -n`/`rg` an acceptable \
                 way to read a bounded range (for normal-sized files always use read_file \
                 with offset/limit).",
                meta.len,
                meta.len as f64 / 1_048_576.0,
                MAX_IN_MEMORY_BYTES as f64 / 1_048_576.0,
            ));
        }

        // A named window of a large file does not need the whole file. Stream it
        // through the world when the world can seek; otherwise the in-memory
        // path below stays the only correct option. `ranges` keeps that path in
        // this first version.
        let window_requested = !has_ranges && (a.offset.is_some() || a.limit.is_some());
        // An Office document is a zip and a PDF a tree of compressed objects:
        // their lines exist only after extraction, so they take the in-memory path.
        let office = super::office::OfficeKind::of(&path);
        let pdf = super::pdf::available()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        if window_requested
            && office.is_none()
            && !pdf
            && meta.len > WINDOW_STREAM_THRESHOLD_BYTES
            && self.world.supports_random_read()
        {
            let offset = a.offset.unwrap_or(1);
            let limit = a.limit.unwrap_or(DEFAULT_READ_LIMIT);
            match stream_single_window(
                self.world.as_ref(),
                &path,
                &a.file_path,
                offset,
                limit,
                &ctx.cancel,
            )
            .await
            {
                Ok(StreamedPage::Text(page)) => return ok(page),
                Ok(StreamedPage::Cancelled) => return err("read_file: cancelled"),
                Ok(StreamedPage::Binary) => {
                    // The image path needs the bytes, but it is capped at
                    // `MAX_IMAGE_BYTES`; everything else gets the hint without a
                    // full read.
                    let image = self.vision
                        && meta.len <= MAX_IMAGE_BYTES
                        && image_media_type(&path).is_some();
                    if !image {
                        return ok(self.undisplayable(&path, &a.file_path, meta.len));
                    }
                }
                // Legacy encodings still need the whole file: fall through.
                Ok(StreamedPage::NotUtf8) => {}
                Err(e) => {
                    return err(format!(
                        "read_file: failed to read {}: {e}",
                        crate::pathnorm::to_display(&path)
                    ))
                }
            }
        }

        let mut bytes = match self
            .world
            .read_bytes_bounded(&path, MAX_IN_MEMORY_BYTES)
            .await
        {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                return err("File grew beyond read_file's in-memory decoder limit during the read.")
            }
            Err(e) => {
                return err(format!(
                    "read_file: failed to read {}: {e}",
                    crate::pathnorm::to_display(&path)
                ))
            }
        };
        let extraction = match office {
            Some(kind) => Some(
                super::office::extract_text(kind, &bytes)
                    .map(|text| (kind.note().to_string(), text)),
            ),
            // The worker has the bytes now; they are not read as text here.
            None if pdf => super::pdf::extract(std::mem::take(&mut bytes), &ctx.cancel)
                .await
                .map(|done| done.map(|e| (e.note, e.text))),
            None => None,
        };
        let extracted = match extraction {
            Some(Ok(extracted)) => Some(extracted),
            Some(Err(_)) if ctx.cancel.is_cancelled() => return err("read_file: cancelled"),
            Some(Err(why)) => {
                return ok(format!(
                    "Could not extract text from {}: {why}.{}",
                    a.file_path,
                    binary_recovery_hint(&path, &a.file_path),
                ))
            }
            None => None,
        };
        if extracted.is_none() && looks_binary(&bytes) {
            // VISION path: an image file read by a model that can SEE → hand back the
            // picture itself (base64) so it reaches the model on a follow-up user
            // message, instead of the "cannot display" text dead-end. Gated on
            // `self.vision` (model capability) AND a recognized image type AND a sane
            // size; anything else keeps the existing binary-text + recovery hint.
            if self.vision && bytes.len() as u64 <= MAX_IMAGE_BYTES {
                if image_media_type(&path).is_some() {
                    // Downscale/re-encode oversized images so a huge screenshot doesn't
                    // blow the per-request body (this image is re-sent on every turn).
                    // One that does not decode is never attached: the provider refuses
                    // it too, and from the history it would fail every request after.
                    let (media_type, data) = match crate::image_normalize::sendable_image(&bytes) {
                        Ok((mt, out)) => {
                            (mt, base64::engine::general_purpose::STANDARD.encode(out))
                        }
                        Err(why) => {
                            return err(format!(
                                "{} cannot be shown: {why}. The file may be damaged, only \
                                 partly written, or in another format than its extension \
                                 says (a HEIC photo renamed .png, for one). It was not \
                                 attached.",
                                a.file_path
                            ));
                        }
                    };
                    return ok_with_images(
                        format!(
                            "[Image: {} ({} bytes) — attached below for the vision model]",
                            a.file_path,
                            bytes.len()
                        ),
                        vec![ImageContent { media_type, data }],
                    );
                }
            }
            return ok(self.undisplayable(&path, &a.file_path, bytes.len() as u64));
        }

        // Decode: prefer UTF-8; fall back to GB18030 (GBK/GB2312 superset) for text-ish
        // extensions. Chinese Windows editors write .txt/.md/.csv as GBK, which a lossy
        // UTF-8 decode would mangle into replacement chars (mojibake). If neither decodes,
        // treat it as binary and hand back a recovery hint.
        let (note, text): (Option<String>, std::borrow::Cow<str>) = match extracted {
            Some((note, text)) => {
                if text.trim().is_empty() {
                    return ok(format!("{note}\n[The document contains no text.]"));
                }
                (Some(note), std::borrow::Cow::Owned(text))
            }
            None => match std::str::from_utf8(&bytes) {
                Ok(s) => (None, std::borrow::Cow::Borrowed(s)),
                Err(_) => match crate::tools::encoding::decode_non_utf8_text(&path, &bytes) {
                    Some(s) => (None, std::borrow::Cow::Owned(s)),
                    None => return ok(self.undisplayable(&path, &a.file_path, bytes.len() as u64)),
                },
            },
        };
        // Extracted text says what it is above its first line.
        let noted = |out: String| match &note {
            Some(note) => format!("{note}\n{out}"),
            None => out,
        };
        // Count and page with iterators instead of collecting `Vec<&str>`: a file
        // containing millions of tiny lines would otherwise spend far more memory
        // on line pointers than on the bounded source bytes themselves.
        let total = text.lines().count();

        // Multi-range: several disjoint windows in one call (collapses N paginated reads).
        // Checked BEFORE the skeleton branch so an explicit ranges request always reads
        // content, and before the single-range slice so it takes precedence.
        if let Some(ranges) = a.ranges.as_deref().filter(|r| !r.is_empty()) {
            return ok(noted(render_multi_range(
                &a.file_path,
                &text,
                total,
                ranges,
            )));
        }

        // codeintel enrichment: outline a large CODE file as a symbol skeleton instead of
        // dumping it (cross-capability composition; only when codeintel is compiled in).
        // A given offset/limit means the model wants a specific range, so skip it.
        #[cfg(feature = "codeintel")]
        if a.offset.is_none() && a.limit.is_none() && total > SKELETON_THRESHOLD {
            if let Some(skel) = crate::codeintel::skeleton(&path, text.as_ref(), &a.file_path) {
                let mut lines = skel.lines().map(str::to_string);
                let head = lines.next().unwrap_or_default();
                return ok(bounded_listing(
                    head,
                    &lines.collect::<Vec<_>>(),
                    "outline lines",
                    "Use grep on this file, or read_file with offset/limit, for the rest",
                ));
            }
        }

        let start = a.offset.unwrap_or(1).max(1); // 1-based
        let start_idx = start - 1;
        if start_idx >= total {
            return ok(noted(format!(
                "[no lines in requested range (start={start}, total={total})]"
            )));
        }
        let page_limit = a.limit.unwrap_or(DEFAULT_READ_LIMIT);
        let requested_end_idx = start_idx.saturating_add(page_limit).min(total);

        let (mut out, end_idx) = render_page(
            &a.file_path,
            text.lines()
                .skip(start_idx)
                .take(requested_end_idx - start_idx)
                .enumerate()
                .map(|(i, line)| render_line(start, start + i, line)),
            start,
            page_limit,
            total,
        );
        if end_idx < total {
            out.push_str(&continuation_footer(
                &a.file_path,
                start,
                end_idx,
                total,
                page_limit,
            ));
        } else if start > 1 {
            out.push_str(&format!(
                "[Showing lines {start}-{end_idx} of {total} (end)]"
            ));
        }
        ok(noted(out))
    }
}

/// What to do when a hint's converter cannot run: plan mode, or a host with no
/// shell, refuses every command, and retrying through another tool only burns turns.
const NO_SHELL_FALLBACK: &str = "\n\
     These commands need shell access. If the shell is unavailable (for example in plan \
     mode), do not retry through another tool: tell the user this file cannot be read \
     right now, and ask for a text export or for shell access.";

/// Build a recovery hint for a file that couldn't be decoded as text. Lets the model
/// pivot to an external converter (pandoc / pdftotext) on the first failure instead
/// of cycling through offset/limit values for 30 turns. Modern Office files
/// (.docx/.xlsx/.pptx) are extracted by `read_file` itself; their hint only shows
/// when extraction failed.
fn binary_recovery_hint(path: &std::path::Path, full_path_str: &str) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let q = shell_quote(full_path_str);
    let hint = match ext.as_str() {
        "doc" => format!(
            "\n\n[Recovery] This is a legacy Word (.doc) binary. Run one of:\n\
             - bash: `antiword {q}`\n\
             - bash: `pandoc {q} -t plain`\n\
             - bash: `catdoc {q}`"
        ),
        "docx" => format!(
            "\n\n[Recovery] This is a modern Word (.docx) — a zip containing XML. Run:\n\
             - bash: `unzip -p {q} word/document.xml | sed 's/<[^>]*>//g'`\n\
             - or: `pandoc {q} -t plain`"
        ),
        "xls" => format!(
            "\n\n[Recovery] Legacy Excel (.xls). Run:\n\
             - bash: `libreoffice --headless --convert-to csv --outdir /tmp {q} && cat /tmp/*.csv`"
        ),
        "xlsx" => format!(
            "\n\n[Recovery] Modern Excel (.xlsx). Run:\n\
             - bash: `libreoffice --headless --convert-to csv --outdir /tmp {q} && cat /tmp/*.csv`\n\
             - or: `unzip -p {q} xl/sharedStrings.xml` (raw string table)"
        ),
        "ppt" | "pptx" => format!(
            "\n\n[Recovery] PowerPoint. Run:\n\
             - bash: `pandoc {q} -t plain`"
        ),
        "pdf" => format!(
            "\n\n[Recovery] PDF. Run:\n\
             - bash: `pdftotext {q} -` (poppler)\n\
             - or: `mutool draw -F txt {q}`"
        ),
        "rtf" => format!(
            "\n\n[Recovery] RTF. Run:\n\
             - bash: `pandoc {q} -t plain`\n\
             - or: `unrtf --text {q}`"
        ),
        _ => {
            return "\n\n[Hint] The file is not UTF-8 and not a recognised text extension. \
             If it's text in another encoding, ask the user; if it's a packaged format \
             (archive, installer, media), there is no point reading it as text."
                .to_string()
        }
    };
    hint + NO_SHELL_FALLBACK
}

/// Minimal shell-quoter for embedding a path in a bash command suggestion.
/// POSIX single-quoted form: wraps in `'`, escapes any existing `'` as `'\''`.
fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str(r"'\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::tool::ToolContext;
    use tokio_util::sync::CancellationToken;

    use crate::world::{DirEntry, FileInfo, FileSystem, FsError, LocalFs};
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Local disk with a counter on the primitive that loads a whole file. A
    /// streamed window must never call it; a small file still may.
    struct SpyWorld {
        inner: LocalFs,
        read_bytes_calls: AtomicUsize,
        random_read: bool,
    }

    impl SpyWorld {
        fn new(root: &std::path::Path) -> Self {
            Self {
                inner: LocalFs::new(root),
                read_bytes_calls: AtomicUsize::new(0),
                random_read: true,
            }
        }
    }

    /// The whole-file reader on the same disk: the reference a streamed window
    /// must match. `ReadFileTool::default()` is no reference — its local disk
    /// can seek, so it streams too.
    async fn in_memory(args: &str, root: &std::path::Path) -> ToolResult {
        let spy = Arc::new(SpyWorld {
            random_read: false,
            ..SpyWorld::new(root)
        });
        let world: Arc<dyn FileSystem> = spy.clone();
        let result = ReadFileTool::with_world(false, world)
            .execute(args, &ctx(root))
            .await;
        assert_eq!(spy.read_bytes_calls.load(Ordering::SeqCst), 1);
        result
    }

    /// Streaming must cost about what a whole read does. Taking each line off
    /// the front of the chunk buffer once made this hundreds of times slower:
    /// every line shifted the rest of the chunk. Measured in a debug build:
    /// about 1.5x a whole read now, about 20x with the quadratic scan; the
    /// bound sits between with room on both sides.
    #[tokio::test]
    async fn a_streamed_window_of_short_lines_costs_about_a_whole_read() {
        let d = tempfile::tempdir().unwrap();
        let body = "123456789\n".repeat(400_000); // ~3.8 MiB of 10-byte lines
        std::fs::write(d.path().join("log.txt"), &body).unwrap();
        let args = r#"{"file_path":"log.txt","offset":399999,"limit":2}"#;

        let started = std::time::Instant::now();
        let whole = in_memory(args, d.path()).await;
        let whole_took = started.elapsed();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let started = std::time::Instant::now();
        let streamed = ReadFileTool::with_world(false, world)
            .execute(args, &ctx(d.path()))
            .await;
        let streamed_took = started.elapsed();

        assert_eq!(streamed.content, whole.content);
        assert_eq!(spy.read_bytes_calls.load(Ordering::SeqCst), 0);
        assert!(
            streamed_took < whole_took * 5 + std::time::Duration::from_millis(100),
            "streamed {streamed_took:?} vs whole {whole_took:?}"
        );
    }

    #[async_trait]
    impl FileSystem for SpyWorld {
        fn describe(&self) -> String {
            self.inner.describe()
        }
        fn root(&self) -> std::path::PathBuf {
            self.inner.root()
        }
        async fn read_bytes(&self, path: &std::path::Path) -> Result<Vec<u8>, FsError> {
            self.read_bytes_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.read_bytes(path).await
        }
        async fn read_byte_range(
            &self,
            path: &std::path::Path,
            offset: u64,
            length: u64,
        ) -> Result<Vec<u8>, FsError> {
            self.inner.read_byte_range(path, offset, length).await
        }
        async fn read_bytes_bounded(
            &self,
            path: &std::path::Path,
            max_bytes: u64,
        ) -> Result<Option<Vec<u8>>, FsError> {
            self.read_bytes_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.read_bytes_bounded(path, max_bytes).await
        }
        async fn read_at(
            &self,
            path: &std::path::Path,
            offset: u64,
            len: usize,
        ) -> Result<Vec<u8>, FsError> {
            self.inner.read_at(path, offset, len).await
        }
        fn supports_random_read(&self) -> bool {
            self.random_read
        }
        async fn write_bytes(&self, path: &std::path::Path, bytes: &[u8]) -> Result<(), FsError> {
            self.inner.write_bytes(path, bytes).await
        }
        async fn create_dir_all(&self, path: &std::path::Path) -> Result<(), FsError> {
            self.inner.create_dir_all(path).await
        }
        async fn list(&self, path: &std::path::Path) -> Result<Vec<DirEntry>, FsError> {
            self.inner.list(path).await
        }
        async fn info(&self, path: &std::path::Path) -> Result<FileInfo, FsError> {
            self.inner.info(path).await
        }
        async fn canonicalize(
            &self,
            path: &std::path::Path,
        ) -> Result<std::path::PathBuf, FsError> {
            self.inner.canonicalize(path).await
        }
    }

    fn big_lines(count: usize) -> String {
        (1..=count)
            .map(|n| format!("{n:06} abcdefghijklmnop\n"))
            .collect()
    }

    #[tokio::test]
    async fn windowed_read_streams_and_matches_the_in_memory_path() {
        let d = tempfile::tempdir().unwrap();
        let body = big_lines(80_000); // ~1.9 MiB, above the stream threshold
        assert!(body.len() as u64 > WINDOW_STREAM_THRESHOLD_BYTES);
        std::fs::write(d.path().join("big.txt"), &body).unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let args = r#"{"file_path":"big.txt","offset":70001,"limit":4}"#;
        let streamed = ReadFileTool::with_world(false, world)
            .execute(args, &ctx(d.path()))
            .await;
        let full = in_memory(args, d.path()).await;

        assert!(!streamed.is_error, "{}", streamed.content);
        assert_eq!(streamed.content, full.content);
        assert!(streamed.content.contains("70001\t070001 abcdefghijklmnop"));
        assert!(
            streamed.content.contains("of 80000"),
            "{}",
            streamed.content
        );
        assert_eq!(
            spy.read_bytes_calls.load(Ordering::SeqCst),
            0,
            "a streamed window must not load the whole file"
        );
    }

    #[tokio::test]
    async fn windowed_read_handles_crlf_and_an_unterminated_tail() {
        let d = tempfile::tempdir().unwrap();
        let mut body = String::new();
        for n in 1..=100_000 {
            body.push_str(&format!("{n:06}\tvalue\r\n"));
        }
        body.push_str("last line without a newline");
        assert!(body.len() as u64 > WINDOW_STREAM_THRESHOLD_BYTES);
        std::fs::write(d.path().join("crlf.txt"), &body).unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        for args in [
            r#"{"file_path":"crlf.txt","offset":69999,"limit":3}"#,
            r#"{"file_path":"crlf.txt","offset":70001,"limit":2}"#,
        ] {
            let streamed = ReadFileTool::with_world(false, world.clone())
                .execute(args, &ctx(d.path()))
                .await;
            let full = in_memory(args, d.path()).await;
            assert_eq!(streamed.content, full.content, "args: {args}");
        }
        assert!(spy.read_bytes_calls.load(Ordering::SeqCst) == 0);
    }

    #[tokio::test]
    async fn windowed_read_truncates_a_giant_line_without_loading_it() {
        let d = tempfile::tempdir().unwrap();
        let mut body = String::from("first\n");
        body.push_str(&"x".repeat(1024 * 1024));
        body.push('\n');
        body.push_str("after\n");
        assert!(body.len() as u64 > WINDOW_STREAM_THRESHOLD_BYTES);
        std::fs::write(d.path().join("giant.txt"), &body).unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let args = r#"{"file_path":"giant.txt","offset":1,"limit":3}"#;
        let streamed = ReadFileTool::with_world(false, world)
            .execute(args, &ctx(d.path()))
            .await;
        let full = in_memory(args, d.path()).await;
        assert_eq!(streamed.content, full.content);
        assert!(
            streamed.content.contains("line truncated to 2000 chars"),
            "{}",
            streamed.content
        );
        assert_eq!(spy.read_bytes_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn windowed_read_keeps_a_giant_utf8_line_cut_mid_character() {
        let d = tempfile::tempdir().unwrap();
        // Three-byte characters: `MAX_LINE_BYTES` (8000) is not a multiple of
        // three, so the retained prefix ends inside a character.
        let mut body = String::from("first\n");
        body.push_str(&"中".repeat(400_000));
        body.push('\n');
        body.push_str("after\n");
        assert!(body.len() as u64 > WINDOW_STREAM_THRESHOLD_BYTES);
        std::fs::write(d.path().join("giant-utf8.txt"), &body).unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let args = r#"{"file_path":"giant-utf8.txt","offset":2,"limit":1}"#;
        let streamed = ReadFileTool::with_world(false, world)
            .execute(args, &ctx(d.path()))
            .await;
        let full = in_memory(args, d.path()).await;
        assert_eq!(streamed.content, full.content);
        assert!(
            streamed.content.contains("line truncated to 2000 chars"),
            "{}",
            streamed.content
        );
        assert_eq!(
            spy.read_bytes_calls.load(Ordering::SeqCst),
            0,
            "a cut through a valid character is still UTF-8"
        );
    }

    #[tokio::test]
    async fn windowed_read_falls_back_for_a_giant_line_that_is_not_utf8() {
        let d = tempfile::tempdir().unwrap();
        let (chinese, _, failed) = encoding_rs::GB18030.encode("中文内容");
        assert!(!failed);
        // A valid ASCII prefix, then GBK bytes inside the retained 8 KiB.
        // Accepting the prefix as a "truncated UTF-8" line would render text
        // the in-memory path decodes as GB18030 instead.
        let mut body = Vec::from(&b"name="[..]);
        while body.len() < 1024 * 1024 {
            body.extend_from_slice(&chinese);
        }
        body.push(b'\n');
        body.extend_from_slice(b"after\n");
        assert!(body.len() as u64 > WINDOW_STREAM_THRESHOLD_BYTES);
        std::fs::write(d.path().join("giant-gbk.txt"), &body).unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let args = r#"{"file_path":"giant-gbk.txt","offset":1,"limit":1}"#;
        let streamed = ReadFileTool::with_world(false, world)
            .execute(args, &ctx(d.path()))
            .await;
        let full = in_memory(args, d.path()).await;
        assert_eq!(streamed.content, full.content);
        assert!(
            streamed.content.contains("name=中文内容"),
            "{}",
            streamed.content
        );
        assert_eq!(
            spy.read_bytes_calls.load(Ordering::SeqCst),
            1,
            "a non-UTF-8 giant line must use the whole-file legacy decoder"
        );
    }

    #[tokio::test]
    async fn windowed_read_falls_back_for_a_legacy_encoding() {
        let d = tempfile::tempdir().unwrap();
        let (line, _, failed) = encoding_rs::GB18030.encode("第一行\n");
        assert!(!failed);
        let mut body = Vec::new();
        for _ in 0..200_000 {
            body.extend_from_slice(&line);
        }
        assert!(body.len() as u64 > WINDOW_STREAM_THRESHOLD_BYTES);
        std::fs::write(d.path().join("gbk.txt"), &body).unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let r = ReadFileTool::with_world(false, world)
            .execute(
                r#"{"file_path":"gbk.txt","offset":2,"limit":1}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("2\t第一行"), "{}", r.content);
        assert_eq!(
            spy.read_bytes_calls.load(Ordering::SeqCst),
            1,
            "the legacy decoder needs the whole file"
        );
    }

    #[tokio::test]
    async fn windowed_read_of_binary_does_not_load_the_file() {
        let d = tempfile::tempdir().unwrap();
        let bytes = vec![0u8; 2 * 1024 * 1024];
        std::fs::write(d.path().join("blob.bin"), &bytes).unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let r = ReadFileTool::with_world(false, world)
            .execute(
                r#"{"file_path":"blob.bin","offset":1,"limit":1}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content
                .starts_with(&format!("Binary file ({} bytes)", bytes.len())),
            "{}",
            r.content
        );
        assert_eq!(spy.read_bytes_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn windowed_read_stops_when_the_caller_cancels() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("big.txt"), big_lines(80_000)).unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let c = ctx(d.path());
        c.cancel.cancel();
        let r = ReadFileTool::with_world(false, world)
            .execute(r#"{"file_path":"big.txt","offset":1,"limit":1}"#, &c)
            .await;
        assert!(r.is_error);
        assert!(r.content.contains("cancelled"), "{}", r.content);
        assert_eq!(
            spy.read_bytes_calls.load(Ordering::SeqCst),
            0,
            "a cancelled scan must stop before falling back to the whole file"
        );
    }

    #[tokio::test]
    async fn windowed_read_past_eof_matches_the_in_memory_message() {
        let d = tempfile::tempdir().unwrap();
        let body = big_lines(70_000);
        std::fs::write(d.path().join("big.txt"), &body).unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let args = r#"{"file_path":"big.txt","offset":999999,"limit":2}"#;
        let streamed = ReadFileTool::with_world(false, world)
            .execute(args, &ctx(d.path()))
            .await;
        let full = in_memory(args, d.path()).await;
        assert_eq!(streamed.content, full.content);
        assert_eq!(spy.read_bytes_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_small_windowed_read_still_uses_the_in_memory_path() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("small.txt"), "one\ntwo\nthree\n").unwrap();

        let spy = Arc::new(SpyWorld::new(d.path()));
        let world: Arc<dyn FileSystem> = spy.clone();
        let r = ReadFileTool::with_world(false, world)
            .execute(
                r#"{"file_path":"small.txt","offset":2,"limit":1}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(r.content.contains("2\ttwo"), "{}", r.content);
        assert_eq!(spy.read_bytes_calls.load(Ordering::SeqCst), 1);
    }

    fn ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            working_dir: dir.to_path_buf(),
            cancel: CancellationToken::new(),
            progress: atomcode_kernel::tool::ProgressSink::noop(),
            requester: None,
        }
    }

    #[test]
    fn lenient_usize_rejects_out_of_domain_values() {
        // Leniency covers integer representations only. It must not guess a
        // fractional value, accept a non-finite value, or saturate overflow.
        for bad in [
            r#"{"file_path":"x","offset":-5.0}"#,  // negative float
            r#"{"file_path":"x","offset":-5}"#,    // bare negative int (untagged → f64)
            r#"{"file_path":"x","limit":"-5"}"#,   // negative as string
            r#"{"file_path":"x","offset":"NaN"}"#, // NaN as string
            r#"{"file_path":"x","offset":"Infinity"}"#,
            r#"{"file_path":"x","offset":3.9}"#,
            r#"{"file_path":"x","limit":"3.9"}"#,
            r#"{"file_path":"x","offset":"340282366920938463463374607431768211455"}"#,
        ] {
            assert!(
                serde_json::from_str::<Args>(bad).is_err(),
                "should reject out-of-domain numeric: {bad}"
            );
        }
        let args: Args =
            serde_json::from_str(r#"{"file_path":"x","offset":2.0,"limit":"3.0"}"#).unwrap();
        assert_eq!(args.offset, Some(2));
        assert_eq!(args.limit, Some(3));
    }

    #[test]
    fn lenient_usize_checks_platform_range_without_saturation() {
        let max = usize::MAX.to_string();
        let args: Args =
            serde_json::from_str(&format!(r#"{{"file_path":"x","offset":"{max}"}}"#)).unwrap();
        assert_eq!(args.offset, Some(usize::MAX));

        let overflow = (usize::MAX as u128 + 1).to_string();
        for input in [
            format!(r#"{{"file_path":"x","offset":{overflow}}}"#),
            format!(r#"{{"file_path":"x","offset":"{overflow}"}}"#),
        ] {
            assert!(
                serde_json::from_str::<Args>(&input).is_err(),
                "must reject a value above this platform's usize range: {input}"
            );
        }
    }

    #[test]
    fn lenient_usize_rejects_ambiguous_f64_integers() {
        // The first value is exact, but must be rejected conservatively because
        // the second distinct decimal input decodes to the same f64 value.
        for input in [
            r#"{"file_path":"x","offset":4503599627370496.0}"#,
            r#"{"file_path":"x","offset":9007199254740992.0}"#,
            r#"{"file_path":"x","offset":9007199254740993.0}"#,
            r#"{"file_path":"x","offset":"9007199254740993.0"}"#,
        ] {
            assert!(
                serde_json::from_str::<Args>(input).is_err(),
                "ambiguous f64 integer must be rejected: {input}"
            );
        }

        let args: Args =
            serde_json::from_str(r#"{"file_path":"x","offset":4503599627370495.0}"#).unwrap();
        assert_eq!(args.offset, Some(4_503_599_627_370_495));
    }

    fn ten_lines() -> String {
        (1..=10)
            .map(|n| format!("l{n}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    }

    #[test]
    fn multi_range_renders_disjoint_windows_in_order() {
        let text = ten_lines();
        let total = text.lines().count();
        let ranges = vec![
            RangeArg {
                offset: Some(2),
                limit: Some(2),
            },
            RangeArg {
                offset: Some(7),
                limit: Some(1),
            },
        ];
        let out = render_multi_range("a.txt", &text, total, &ranges);
        assert!(out.contains("[Lines 2-3]"), "{out}");
        assert!(out.contains("2\tl2\nl3\n"), "{out}");
        assert!(out.contains("[Lines 7-7]\n7\tl7\n"), "{out}");
        // only the requested windows — unrequested lines are absent
        assert!(!out.contains("l1") && !out.contains("l5"), "{out}");
        // rendered in request order
        assert!(out.find("[Lines 2-3]") < out.find("[Lines 7-7]"), "{out}");
    }

    #[test]
    fn multi_range_reports_out_of_bounds_window_gracefully() {
        let text = ten_lines();
        let out = render_multi_range(
            "a.txt",
            &text,
            10,
            &[RangeArg {
                offset: Some(99),
                limit: Some(3),
            }],
        );
        assert!(out.contains("beyond end of file"), "{out}");
    }

    #[test]
    fn multi_range_shares_one_output_budget() {
        // Many wide ranges must not exceed the single-page byte cap; overflow is reported.
        let text = (1..=5000)
            .map(|n| format!("{n}: {}", "x".repeat(200)))
            .collect::<Vec<_>>()
            .join("\n");
        let total = text.lines().count();
        let ranges: Vec<RangeArg> = (1..=50)
            .map(|k| RangeArg {
                offset: Some(k * 50),
                limit: Some(20),
            })
            .collect();
        let out = render_multi_range("big.txt", &text, total, &ranges);
        assert!(
            out.len() <= MAX_READ_OUTPUT_BYTES,
            "exceeded budget: {}",
            out.len()
        );
        assert!(out.contains("Output budget reached"), "{out}");

        // One window alone, longer than the budget: it does not claim lines it left out.
        let range = RangeArg {
            offset: Some(1),
            limit: Some(1500),
        };
        let out = render_multi_range("big.txt", &text, total, &[range]);
        assert!(out.len() <= MAX_READ_OUTPUT_BYTES);
        assert!(!out.contains("[Lines 1-1500]"));
        let last = out.lines().filter(|line| line.contains("xxx")).count();
        assert!(out.contains(&format!("[Lines 1-{last}]")), "{last}");
        assert!(
            out.contains(&format!("Continue with offset={}.", last + 1)),
            "{last}"
        );
    }

    #[tokio::test]
    async fn ranges_take_precedence_over_a_zero_top_level_limit() {
        // A multi-range read ignores top-level offset/limit, so `limit:0` must NOT be
        // rejected when `ranges` is present (precedence honored).
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let r = ReadFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","limit":0,"ranges":[{"offset":2,"limit":1}]}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("2\ttwo"), "{}", r.content);
        // top-level limit:0 alone still errors (no ranges)
        let r0 = ReadFileTool::default()
            .execute(r#"{"file_path":"a.txt","limit":0}"#, &ctx(d.path()))
            .await;
        assert!(
            r0.is_error && r0.content.contains("at least 1"),
            "{}",
            r0.content
        );
    }

    #[tokio::test]
    async fn ranges_param_reads_multiple_windows_and_bypasses_skeleton() {
        let d = tempfile::tempdir().unwrap();
        // >300 code symbols → a plain read would return a skeleton; ranges must bypass it.
        let body = (1..=400)
            .map(|n| format!("fn f{n}() {{}}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(d.path().join("a.rs"), &body).unwrap();
        let r = ReadFileTool::default()
            .execute(
                r#"{"file_path":"a.rs","ranges":[{"offset":10,"limit":2},{"offset":300,"limit":1}]}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("10\tfn f10()"), "{}", r.content);
        assert!(r.content.contains("300\tfn f300()"), "{}", r.content);
        assert!(
            !r.content.contains("File skeleton"),
            "ranges must bypass skeleton: {}",
            r.content
        );
        // an unrequested line must not appear
        assert!(!r.content.contains("200\tfn f200()"), "{}", r.content);
    }

    #[tokio::test]
    async fn reads_with_line_numbers() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "first\nsecond\nthird\n").unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"a.txt"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error);
        assert_eq!(r.content, "1\tfirst\nsecond\nthird\n");
    }

    /// A number on every line is an eighth of a read. The first and every tenth have
    /// one, and so has a line whose own text would pass for a numbered one.
    #[tokio::test]
    async fn the_first_line_of_a_window_and_every_tenth_are_numbered() {
        let d = tempfile::tempdir().unwrap();
        let mut lines: Vec<String> = (1..=32).map(|n| format!("text {n}")).collect();
        lines[24] = "7\tseven".into();
        std::fs::write(d.path().join("a.txt"), lines.join("\n") + "\n").unwrap();
        let r = ReadFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","offset":8,"limit":24}"#,
                &ctx(d.path()),
            )
            .await;
        let numbered: Vec<&str> = r.content.lines().filter(|l| l.contains('\t')).collect();
        assert_eq!(
            numbered,
            [
                "8\ttext 8",
                "10\ttext 10",
                "20\ttext 20",
                "25\t7\tseven",
                "30\ttext 30"
            ]
        );
        assert!(r.content.contains("\ntext 9\n"), "{}", r.content);
    }

    #[tokio::test]
    async fn image_file_returns_base64_for_vision_model() {
        // A vision-capable model must SEE the image: read_file base64-encodes the
        // bytes into the result's `images` instead of the "Binary file" text dead-end.
        let d = tempfile::tempdir().unwrap();
        // A real (tiny) JPEG: one that does not decode is never attached.
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(8, 8))
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let bytes = jpeg.as_slice();
        std::fs::write(d.path().join("cover.jpg"), bytes).unwrap();
        let r = ReadFileTool::new(true)
            .execute(r#"{"file_path":"cover.jpg"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert_eq!(r.images.len(), 1, "vision model must receive the image");
        assert_eq!(r.images[0].media_type, "image/jpeg");
        assert_eq!(
            r.images[0].data,
            base64::engine::general_purpose::STANDARD.encode(bytes),
            "image bytes must be base64-encoded losslessly"
        );
        assert!(!r.content.starts_with("Binary file"), "{}", r.content);
        assert!(r.content.contains("cover.jpg"), "{}", r.content);
    }

    /// A picture that does not decode is refused by the provider (`unsupported
    /// image`) — and since a tool's image stays in the history, so was every
    /// request after it. It must never be attached; the model is told why.
    #[tokio::test]
    async fn an_image_that_does_not_decode_is_not_attached() {
        let d = tempfile::tempdir().unwrap();
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(32, 32))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(d.path().join("cut.png"), &png[..png.len() / 2]).unwrap();
        let r = ReadFileTool::new(true)
            .execute(r#"{"file_path":"cut.png"}"#, &ctx(d.path()))
            .await;
        assert!(
            r.images.is_empty(),
            "a broken image must not reach the model"
        );
        assert!(r.is_error, "{}", r.content);
        assert!(r.content.contains("cut.png"), "{}", r.content);
    }

    #[test]
    fn description_is_vision_aware() {
        // Discoverability contract (guards against a future edit inverting/dropping the
        // `self.vision` branch): a vision model is told it can SEE images and should read
        // them proactively; a text-only model is warned NOT to treat image files as text.
        let vision_tool = ReadFileTool::new(true);
        let text_tool = ReadFileTool::new(false);
        let vision = vision_tool.description();
        let text_only = text_tool.description();
        assert!(
            vision.contains("You can see images"),
            "vision desc: {vision}"
        );
        assert!(vision.contains("proactively"), "vision desc: {vision}");
        assert!(
            text_only.contains("cannot display image"),
            "text-only desc must warn: {text_only}"
        );
        assert!(
            !text_only.contains("You can see images"),
            "text-only must NOT advertise vision: {text_only}"
        );
        // Both keep the shared base and are actually different.
        assert!(vision.starts_with("Read a file") && text_only.starts_with("Read a file"));
        assert_ne!(
            vision, text_only,
            "the two descriptions must differ by capability"
        );
    }

    /// A text-only model gets no image, and is told it is one it cannot see —
    /// not that the file is some unknown binary.
    #[tokio::test]
    async fn a_text_only_model_is_told_it_cannot_see_the_picture() {
        let d = tempfile::tempdir().unwrap();
        let bytes: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        std::fs::write(d.path().join("cover.jpg"), bytes).unwrap();
        // Paged and whole reads take different paths to the same answer.
        for args in [
            r#"{"file_path":"cover.jpg"}"#,
            r#"{"file_path":"cover.jpg","offset":1,"limit":5}"#,
            r#"{"file_path":"cover.jpg","ranges":[{"offset":1,"limit":5}]}"#,
        ] {
            let r = ReadFileTool::new(false).execute(args, &ctx(d.path())).await;
            assert!(!r.is_error);
            assert!(
                r.images.is_empty(),
                "text-only model must NOT receive an image"
            );
            assert!(
                r.content.starts_with("Image file (6 bytes)"),
                "{}",
                r.content
            );
            assert!(r.content.contains("cannot view images"), "{}", r.content);
            assert!(!r.content.contains("Binary file"), "{}", r.content);
        }
    }

    /// Over the size cap a vision model is told the size is the problem, not to
    /// change models.
    #[tokio::test]
    async fn a_picture_over_the_cap_says_so_to_a_vision_model() {
        let d = tempfile::tempdir().unwrap();
        let mut bytes = vec![0u8; MAX_IMAGE_BYTES as usize + 1];
        bytes[..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        std::fs::write(d.path().join("huge.jpg"), bytes).unwrap();
        let r = ReadFileTool::new(true)
            .execute(r#"{"file_path":"huge.jpg"}"#, &ctx(d.path()))
            .await;
        assert!(r.images.is_empty());
        assert!(r.content.contains("limit is 4 MiB"), "{}", r.content);
        assert!(!r.content.contains("cannot view images"), "{}", r.content);
    }

    #[tokio::test]
    async fn non_image_binary_stays_text_even_for_vision_model() {
        // A vision model reading a NON-image binary (e.g. a PDF) still gets the text
        // dead-end + recovery hint — only true images become `images`.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("report.pdf"), b"%PDF-1.4\0\0\0binary blob").unwrap();
        let r = ReadFileTool::new(true)
            .execute(r#"{"file_path":"report.pdf"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.images.is_empty(),
            "non-image binary must not be sent as an image"
        );
        assert!(r.content.starts_with("Binary file"), "{}", r.content);
    }

    #[tokio::test]
    async fn offset_and_limit_slice() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
        let r = ReadFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","offset":2,"limit":2}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(r.content.starts_with("2\tl2\nl3\n"), "{}", r.content);
        assert!(!r.content.contains("l1"), "{}", r.content);
        assert!(!r.content.contains("l4"), "{}", r.content);
        assert!(
            r.content.contains(
                r#"[Showing lines 2-3 of 5. Continue with read_file({"file_path":"a.txt","limit":2,"offset":4})]"#
            ),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn omitted_limit_uses_a_bounded_page_with_an_actionable_continuation() {
        let d = tempfile::tempdir().unwrap();
        // Just over the 1500-line default page (short lines, so the LINE cap binds before
        // the 50 KiB byte budget) → one bounded page + an actionable continuation.
        let text = (1..=1600)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(d.path().join("notes.txt"), text).unwrap();

        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"notes.txt"}"#, &ctx(d.path()))
            .await;

        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("1500\tline 1500"), "{}", r.content);
        assert!(!r.content.contains("1501\tline 1501"), "{}", r.content);
        assert!(
            r.content.contains(
                r#"Continue with read_file({"file_path":"notes.txt","limit":1500,"offset":1501})"#
            ),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn read_page_is_bounded_by_its_own_budget_not_the_artifact_threshold() {
        let d = tempfile::tempdir().unwrap();
        // ~200 wide lines (~100 KiB) so the page overflows the 50 KiB read budget and must
        // paginate — proving the bound is the read budget, not the artifact threshold.
        let text = (1..=200)
            .map(|n| format!("line {n} {}", "x".repeat(500)))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(d.path().join("wide.txt"), text).unwrap();

        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"wide.txt"}"#, &ctx(d.path()))
            .await;

        assert!(!r.is_error, "{}", r.content);
        // read_file is EXEMPT from the artifact head/tail middleware, so a page is bounded
        // by its OWN budget and keeps full line-based pagination.
        assert!(
            r.content.len() <= MAX_READ_OUTPUT_BYTES,
            "page must stay within the read budget: {} bytes",
            r.content.len()
        );
        // The page fills a substantial slice of read_file's OWN budget and paginates via
        // its own mechanism — so it is the read budget bounding the page, not some smaller
        // cap. (The middleware EXEMPTION itself is tested where the middleware actually
        // runs: `output_artifact::self_bounding_tool_output_passes_through_whole`; this
        // test constructs `ReadFileTool::execute` directly, so no middleware is in path.)
        assert!(
            r.content.len() > MAX_READ_OUTPUT_BYTES / 2,
            "a wide page should substantially fill the read budget: {} bytes",
            r.content.len()
        );
        assert!(
            r.content.contains("Continue with read_file("),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn files_above_the_legacy_five_mib_cutoff_use_default_pagination() {
        let d = tempfile::tempdir().unwrap();
        let line = format!("{}\n", "x".repeat(1023));
        std::fs::write(d.path().join("large.txt"), line.repeat(5 * 1024 + 1)).unwrap();

        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"large.txt"}"#, &ctx(d.path()))
            .await;

        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("Continue with read_file("),
            "{}",
            r.content
        );
        assert!(
            r.content.len() <= MAX_READ_OUTPUT_BYTES,
            "{} bytes",
            r.content.len()
        );
    }

    #[test]
    fn oversized_continuation_path_uses_a_compact_footer() {
        // Path long enough that the detailed footer exceeds the read budget (now 50 KiB),
        // forcing the compact, path-free continuation line.
        let footer = continuation_footer(&"x".repeat(60_000), 1, 10, 100, 300);
        assert!(!footer.contains("file_path"), "{footer}");
        assert!(footer.contains("offset=11"), "{footer}");
        assert!(footer.len() < MAX_READ_OUTPUT_BYTES, "{}", footer.len());
    }

    #[tokio::test]
    async fn hard_in_memory_ceiling_applies_even_to_explicit_slices() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("huge.txt");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_IN_MEMORY_BYTES + 1).unwrap();

        let r = ReadFileTool::default()
            .execute(
                r#"{"file_path":"huge.txt","offset":1,"limit":1}"#,
                &ctx(d.path()),
            )
            .await;

        assert!(r.is_error);
        assert!(r.content.contains("in-memory decoder"), "{}", r.content);
    }

    #[tokio::test]
    async fn explicit_limit_can_read_beyond_the_default_line_page() {
        let d = tempfile::tempdir().unwrap();
        let text = (1..=350)
            .map(|n| format!("l{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(d.path().join("short-lines.txt"), text).unwrap();

        let r = ReadFileTool::default()
            .execute(
                r#"{"file_path":"short-lines.txt","offset":1,"limit":350}"#,
                &ctx(d.path()),
            )
            .await;

        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("350\tl350"), "{}", r.content);
        assert!(
            !r.content.contains("Continue with read_file("),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn zero_limit_is_rejected() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("notes.txt"), "hello").unwrap();

        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"notes.txt","limit":0}"#, &ctx(d.path()))
            .await;

        assert!(r.is_error);
        assert!(r.content.contains("must be at least 1"), "{}", r.content);
    }

    #[tokio::test]
    async fn binary_file_is_reported() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("b.bin"), [0u8, 1, 2, 3, 0, 255]).unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"b.bin"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error);
        assert!(r.content.starts_with("Binary file"), "{}", r.content);
    }

    #[tokio::test]
    async fn decodes_utf16_by_its_mark() {
        use crate::tools::encoding::{encode, FileEncoding};
        let d = tempfile::tempdir().unwrap();
        // Long enough for a window of it to be streamed.
        let text = "结果 of the build 😀\r\n".repeat(40_000);
        for encoding in [FileEncoding::Utf16Le, FileEncoding::Utf16Be] {
            std::fs::write(d.path().join("out"), encode(&text, encoding).unwrap()).unwrap();
            for args in [
                r#"{"file_path":"out"}"#,
                r#"{"file_path":"out","offset":39999}"#,
            ] {
                let r = ReadFileTool::default().execute(args, &ctx(d.path())).await;
                assert!(
                    r.content.contains("\t结果 of the build 😀\n"),
                    "{}",
                    r.content
                );
            }
        }
        // The mark alone proves nothing: an odd byte, UTF-32, half a surrogate pair.
        for bytes in [
            &b"\xff\xfea\0b"[..],
            b"\xff\xfe\0\0a\0\0\0",
            b"\xff\xfe\x3d\xd8",
        ] {
            std::fs::write(d.path().join("out"), bytes).unwrap();
            let r = ReadFileTool::default()
                .execute(r#"{"file_path":"out"}"#, &ctx(d.path()))
                .await;
            assert!(r.content.starts_with("Binary file"), "{}", r.content);
        }
    }

    #[tokio::test]
    async fn decodes_gbk_text_file() {
        // Chinese Windows editors write .txt/.md as GBK/GB18030, not UTF-8.
        // from_utf8_lossy would mangle these into replacement chars (mojibake);
        // a GB18030 fallback must recover the original text.
        let d = tempfile::tempdir().unwrap();
        let (gbk, _, had_err) = encoding_rs::GB18030.encode("你好，世界");
        assert!(!had_err);
        std::fs::write(d.path().join("notes.txt"), &gbk).unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"notes.txt"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content.contains("你好，世界"),
            "GBK should decode, got: {}",
            r.content
        );
    }

    #[tokio::test]
    async fn binary_file_includes_recovery_hint() {
        // A binary with a recognised document extension should pivot the model to an
        // external converter on the first failure, not leave it cycling offset/limit.
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("report.pdf"), b"%PDF-1.4\0\0\0binary blob").unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"report.pdf"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.starts_with("Binary file"), "{}", r.content);
        assert!(
            r.content.contains("pdftotext"),
            "pdf recovery hint, got: {}",
            r.content
        );
        assert!(
            r.content.contains("do not retry through another tool"),
            "a shell hint must say what to do without a shell (plan mode), got: {}",
            r.content
        );
    }

    /// A .docx needs no shell: its text comes back paged like any text file,
    /// under a note saying what was extracted. Plan mode blocks the shell, so
    /// this is the only way a requirements document can be read there.
    #[tokio::test]
    async fn a_word_document_reads_as_text_without_a_shell() {
        let d = tempfile::tempdir().unwrap();
        let body = concat!(
            r#"<w:p><w:r><w:t>需求变更</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>规则 2：二次人脸</w:t></w:r></w:p>"#,
        );
        std::fs::write(
            d.path().join("需求.docx"),
            crate::tools::office::tests::docx(body),
        )
        .unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"需求.docx"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(
            r.content
                .starts_with("[Text extracted from a Word document"),
            "{}",
            r.content
        );
        assert!(r.content.contains("需求变更"), "{}", r.content);
        assert!(!r.content.contains("Binary file"), "{}", r.content);
        let second = ReadFileTool::default()
            .execute(
                r#"{"file_path":"需求.docx","offset":2,"limit":1}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            second.content.contains("规则 2：二次人脸"),
            "{}",
            second.content
        );
        assert!(!second.content.contains("需求变更"), "{}", second.content);
    }

    #[tokio::test]
    async fn a_document_that_cannot_be_extracted_says_why() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("broken.docx"), b"PK\x03\x04\0\0 truncated").unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"broken.docx"}"#, &ctx(d.path()))
            .await;
        assert!(
            r.content.starts_with(
                "Could not extract text from broken.docx: the file is not a valid zip"
            ),
            "{}",
            r.content
        );
        assert!(
            r.content.contains("do not retry through another tool"),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn a_directory_of_very_many_files_is_listed_in_part() {
        let d = tempfile::tempdir().unwrap();
        for n in 0..1200 {
            let name = format!("{n:04}-{}", "generated".repeat(7));
            std::fs::write(d.path().join(name), "").unwrap();
        }
        let args = serde_json::json!({ "file_path": d.path() }).to_string();
        let r = ReadFileTool::default().execute(&args, &ctx(d.path())).await;
        assert!(!r.is_error);
        assert!(
            r.content.len() <= MAX_READ_OUTPUT_BYTES,
            "{}",
            r.content.len()
        );
        assert!(r.content.contains("0000-") && !r.content.contains("1199-"));
        assert!(r.content.contains("of 1200 entries shown"), "{}", r.content);
    }

    #[tokio::test]
    async fn directory_lists_contents() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("x.txt"), "hi").unwrap();
        std::fs::create_dir(d.path().join("sub")).unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"."}"#, &ctx(d.path()))
            .await;
        assert!(r.content.contains("is a directory"), "{}", r.content);
        assert!(r.content.contains("sub/"), "{}", r.content);
        assert!(r.content.contains("x.txt"), "{}", r.content);
    }

    #[tokio::test]
    async fn missing_file_errors() {
        let d = tempfile::tempdir().unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"nope.txt"}"#, &ctx(d.path()))
            .await;
        assert!(r.is_error);
        assert!(r.content.contains("no such file"), "{}", r.content);
    }

    /// `read_file` is the single biggest source of not-found failures in the field (234 in 14
    /// days), for the same reason as grep/glob: a guessed path with no clue about where the
    /// tree actually stops.
    #[tokio::test]
    async fn missing_file_error_carries_the_nearest_existing_ancestor() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("app")).unwrap();
        std::fs::write(d.path().join("app/build.gradle"), "").unwrap();
        let r = ReadFileTool::default()
            .execute(
                r#"{"file_path":"app/src/main/AndroidManifest.xml"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(r.is_error, "{}", r.content);
        assert!(
            r.content.contains("Nearest existing directory"),
            "{}",
            r.content
        );
        assert!(r.content.contains("build.gradle"), "{}", r.content);
    }

    #[tokio::test]
    async fn lenient_offset_limit_accepts_float_strings() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "l1\nl2\nl3\nl4\n").unwrap();
        // Weak models send "2.0" / "2.0" instead of integers.
        let r = ReadFileTool::default()
            .execute(
                r#"{"file_path":"a.txt","offset":"2.0","limit":"2.0"}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.starts_with("2\tl2\nl3\n"), "{}", r.content);
        assert!(!r.content.contains("l4"), "{}", r.content);
    }

    #[cfg(feature = "codeintel")]
    #[tokio::test]
    async fn large_code_file_returns_skeleton() {
        let d = tempfile::tempdir().unwrap();
        let mut src = String::from("fn alpha() {\n");
        for _ in 0..350 {
            src.push_str("    let _ = 1;\n");
        }
        src.push_str("}\nfn beta() {}\n");
        std::fs::write(d.path().join("big.rs"), &src).unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"big.rs"}"#, &ctx(d.path()))
            .await;
        assert!(!r.is_error, "{}", r.content);
        assert!(r.content.contains("File skeleton"), "{}", r.content);
        assert!(
            r.content.contains("alpha") && r.content.contains("beta"),
            "{}",
            r.content
        );
        assert!(
            !r.content.contains("let _ = 1;"),
            "skeleton must not dump bodies: {}",
            r.content
        );
    }

    #[cfg(feature = "codeintel")]
    #[tokio::test]
    async fn offset_bypasses_skeleton() {
        let d = tempfile::tempdir().unwrap();
        let mut src = String::from("fn f() {}\n");
        for i in 0..400 {
            src.push_str(&format!("// line {i}\n"));
        }
        std::fs::write(d.path().join("big.rs"), &src).unwrap();
        let r = ReadFileTool::default()
            .execute(
                r#"{"file_path":"big.rs","offset":1,"limit":3}"#,
                &ctx(d.path()),
            )
            .await;
        assert!(
            !r.content.contains("File skeleton"),
            "offset/limit must bypass skeleton: {}",
            r.content
        );
        assert!(r.content.contains("1\tfn f"), "{}", r.content);
    }

    #[cfg(feature = "codeintel")]
    #[tokio::test]
    async fn skeleton_threshold_boundary() {
        let d = tempfile::tempdir().unwrap();
        // exactly 300 lines (fn + 299 fillers) → total > 300 is false → full read
        let mut at = String::from("fn f() {}\n");
        for _ in 0..299 {
            at.push_str("// x\n");
        }
        std::fs::write(d.path().join("at.rs"), &at).unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"at.rs"}"#, &ctx(d.path()))
            .await;
        assert!(
            !r.content.contains("File skeleton"),
            "300 lines must NOT skeleton: {}",
            r.content
        );
        // 301 lines → skeleton
        let mut over = String::from("fn f() {}\n");
        for _ in 0..300 {
            over.push_str("// x\n");
        }
        std::fs::write(d.path().join("over.rs"), &over).unwrap();
        let r2 = ReadFileTool::default()
            .execute(r#"{"file_path":"over.rs"}"#, &ctx(d.path()))
            .await;
        assert!(
            r2.content.contains("File skeleton"),
            "301 lines must skeleton: {}",
            r2.content
        );
    }

    #[cfg(feature = "codeintel")]
    #[tokio::test]
    async fn large_symbolless_code_file_falls_back_to_a_bounded_page() {
        // A .rs past the 1500-line default page with NO symbols (only comments) has no
        // skeleton, so it falls back to the same bounded page as other text files.
        let d = tempfile::tempdir().unwrap();
        let mut src = String::new();
        for i in 0..1600 {
            src.push_str(&format!("// comment {i}\n"));
        }
        std::fs::write(d.path().join("c.rs"), &src).unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"c.rs"}"#, &ctx(d.path()))
            .await;
        assert!(!r.content.contains("File skeleton"), "{}", r.content);
        assert!(r.content.contains("comment 0"), "{}", r.content);
        assert!(!r.content.contains("comment 1500"), "{}", r.content);
        assert!(
            r.content.contains("Continue with read_file("),
            "{}",
            r.content
        );
    }

    #[cfg(feature = "codeintel")]
    #[tokio::test]
    async fn large_non_code_file_uses_a_bounded_page() {
        // .txt has no tree-sitter language, so it uses normal bounded pagination.
        // Short lines, so the 1500-line cap binds before the 50 KiB byte budget.
        let d = tempfile::tempdir().unwrap();
        let mut src = String::new();
        for i in 0..1600 {
            src.push_str(&format!("line {i}\n"));
        }
        std::fs::write(d.path().join("big.txt"), &src).unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"big.txt"}"#, &ctx(d.path()))
            .await;
        assert!(!r.content.contains("File skeleton"), "{}", r.content);
        assert!(r.content.contains("line 0"), "{}", r.content);
        assert!(!r.content.contains("line 1500"), "{}", r.content);
        assert!(
            r.content.contains("Continue with read_file("),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn long_line_is_truncated() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("long.txt"), "x".repeat(5000)).unwrap();
        let r = ReadFileTool::default()
            .execute(r#"{"file_path":"long.txt"}"#, &ctx(d.path()))
            .await;
        assert!(
            r.content.contains("line truncated to 2000 chars"),
            "{}",
            r.content
        );
    }

    #[test]
    fn read_file_is_parallel_safe() {
        let t = ReadFileTool::new(false); // vision flag irrelevant here
        assert!(t.read_only_hint(), "read_file has no side effects");
        assert!(t.parallel_safe("{}"), "read_file may run concurrently");
    }
}
