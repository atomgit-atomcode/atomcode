//! The picture on a Unix clipboard.
//!
//! ## Why the bytes are read, and not the name
//!
//! Every clipboard reader that goes by the MIME *name* is one owner away from
//! reading nothing at all. Qt-based screenshot tools (WeChat's among them) put
//! a plain 24bpp BMP on the clipboard and advertise it under *every* image
//! MIME at once — `image/png`, `image/jpeg`, `image/bmp`,
//! `application/x-qt-image` — so a reader that believes the name is handed
//! bytes its PNG decoder refuses, and the picture reads as "no image". The
//! bytes are the only trustworthy witness; the name is a claim.
//!
//! So the picture is read as **bytes** and decoded by its own magic
//! (`image_normalize::clipboard_image`), never by the name it was asked for.
//!
//! ## Why the reading happens in a child process
//!
//! The paste runs on the thread that draws the screen, so a read that waits
//! on a busy clipboard owner is a frozen screen, and decoding a
//! 34-megapixel screenshot takes the better part of a second. Both belong off
//! that thread.
//!
//! So the reading — clipboard, decode, shrink, re-encode — happens in a child,
//! and the parent gives up on it at a deadline, killing it and with it
//! anything it started (`read_child_with_limit`). The child is this same
//! program, re-executed with a marker in its environment; it reads the
//! clipboard, decodes the picture, shrinks it to the send budget and
//! re-encodes it, and writes the result to its standard output. The parent
//! waits for a small, finished answer.
//!
//! ## The order of the backends
//!
//! * The X11 selection, which XWayland bridges onto the Wayland clipboard.
//!   This is the first road tried: it is focus-free, needs no window of our
//!   own, and hands the owner's bytes over unchanged (BMP under `image/png`
//!   included).
//! * `wl-paste` through the core `wl_data_device` protocol. That protocol is
//!   focus-bound — a client receives the selection only when it has keyboard
//!   focus — so `wl-paste` raises a window to take it, which may flash. It is
//!   the fallback for compositors where the X11 bridge is absent.
//!
//! `wlr-data-control-v1` / `ext-data-control-v1` are the focus-free Wayland
//! protocols of the future, but no compositor this crate runs on today
//! (GNOME included) implements them, so they are noted rather than guessed at.
//!
//! Every step is optional. A backend that is absent, refuses, or answers with
//! something that is not a picture is not an error — the next one is tried.
//!
//! ## "Could not read" is not "there is none"
//!
//! An owner that hangs must not be recorded as an empty clipboard: the
//! picture that was there would be forgotten and offered again as new once
//! the clipboard answers. So a failed read trips the **same** stall gate
//! macOS uses (`CLIPBOARD_STALL`), and the screen's own
//! `clipboard_unresponsive()` then says so — no new contract, no second
//! answer to ask for.

use std::io::Write;
use std::process::Command;
use std::time::{Duration, Instant};

use super::{ChildRead, CLIPBOARD_HELPER_ENV, CLIPBOARD_STALL};

/// The marker that asks for the picture itself.
pub(super) const KIND_IMAGE: &str = "linux-image";

/// The marker that asks only whether a picture is there.
pub(super) const KIND_MARK: &str = "linux-image-mark";

/// The marker that asks for the clipboard's text.
pub(super) const KIND_TEXT: &str = "linux-text";

/// How long the whole read may take before the clipboard is left alone.
///
/// One bound for the whole chain, not one per backend: the read happens on
/// the thread that draws the screen, so the sum of the backends is what the
/// person waits for. This matches the bound `arboard` itself uses for a
/// single read.
const READ_LIMIT: Duration = Duration::from_secs(4);

/// How long the child may spend asking the clipboard, inside [`READ_LIMIT`].
///
/// The child also decodes, shrinks and re-encodes the picture after it has
/// the bytes; stopping the asking well before the parent's deadline leaves
/// the rest of the bound for that work, so a slow owner cannot use the whole
/// bound and have the finished answer killed in flight.
const FETCH_LIMIT: Duration = Duration::from_secs(2);

/// The bound on a display an SSH connection forwards.
///
/// A forwarded display carries the picture over the network before it is
/// read, so the local bound is not enough: a few megabytes of screenshot
/// cross the wire first. The outer budget in `x11_forward` (ten seconds) is
/// longer than the local one for exactly this reason, and this bound stays
/// inside it — otherwise the inner read would be killed while the outer one
/// was still waiting, and the paste would answer "no picture" for a picture
/// that was on its way.
const FORWARDED_READ_LIMIT: Duration = Duration::from_secs(8);

/// How much of the forwarded bound may go to asking the clipboard.
const FORWARDED_FETCH_LIMIT: Duration = Duration::from_secs(6);

/// The bound for a read on this machine.
///
/// The parent and the child both read the same environment, so they agree on
/// the bound without passing it across.
fn read_limit() -> Duration {
    bounds_for(crate::x11_forward::forwarded_display()).0
}

/// The bound for asking the clipboard, inside [`read_limit`].
fn fetch_limit() -> Duration {
    if crate::x11_forward::forwarded_display() {
        FORWARDED_FETCH_LIMIT
    } else {
        FETCH_LIMIT
    }
}

/// The bounds for a display, over the decision rather than the environment.
///
/// The decision is "is this display one an SSH connection forwards", and the
/// environment answers it through [`crate::x11_forward::forwarded_display`].
/// Judged here over that decision, so the rule can be read without a
/// forwarded display in the room.
fn bounds_for(forwarded: bool) -> (Duration, Duration) {
    if forwarded {
        (FORWARDED_READ_LIMIT, FORWARDED_FETCH_LIMIT)
    } else {
        (READ_LIMIT, FETCH_LIMIT)
    }
}

/// The image flavours to ask for, best first.
///
/// PNG is lossless and keeps text and lines crisp, so it is asked for first;
/// JPEG next; then whatever else an owner may keep a picture under. The order
/// is a preference, not a requirement — the bytes that come back are decoded
/// by their own magic, so an owner that answers with a different flavour than
/// the one asked for is still read correctly.
///
/// `application/x-qt-image` is in the list because that is the name a Qt
/// application keeps a picture under, and Qt is what the screenshot tools
/// that mislabel their pictures are written in.
const PREFERRED_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/bmp",
    "image/webp",
    "image/gif",
    "application/x-qt-image",
];

/// The text flavours to ask for, best first.
const TEXT_TYPES: &[&str] = &["text/plain;charset=utf-8", "text/plain"];

/// The frame a child writes when it found the picture.
const FRAME_IMAGE: &[u8; 6] = b"ATIMG1";

/// The frame a child writes when it found that a picture is there.
const FRAME_MARK: &[u8; 6] = b"ATMK01";

/// The frame a child writes when it found text.
const FRAME_TEXT: &[u8; 6] = b"ATTX01";

/// The gate the **look** trips when it could not read the clipboard.
///
/// Separate from the paste's gate on purpose: on a session with no X11
/// bridge the look fails every time — there is no focus-free road to look
/// along — and if it shared the paste's gate it would close the one road
/// that does work, the `wl-paste` fallback an explicit paste takes.
static LOOK_STALL: super::StallGate = super::StallGate::new();

/// Whether the look has been unable to read the clipboard lately.
///
/// The screen asks this before it treats an empty answer as the truth: "no
/// picture" and "nobody answered" are different facts, and only the second
/// one is a reason to keep what was seen before.
pub(super) fn look_unavailable() -> bool {
    LOOK_STALL.holding(Instant::now())
}

/// The picture, as the model will carry it.
pub(super) struct Picture {
    /// The type the bytes really are, after the child re-encoded them.
    pub media_type: String,
    /// The encoded picture.
    pub data: Vec<u8>,
}

/// Read the picture on the clipboard, if there is one.
///
/// `None` when the clipboard holds no picture, or when it could not be read
/// in time. That is the ordinary answer, not an error: the caller says
/// "there is no picture" and moves on.
pub(super) fn read_picture() -> Option<Picture> {
    match run_child(KIND_IMAGE) {
        ChildRead::Done(bytes) if !bytes.is_empty() => parse_picture(&bytes),
        _ => None,
    }
}

/// Whether a picture is on the clipboard, and which one.
///
/// `None` when there is no picture. A read that could not be answered is
/// **not** reported as "no picture": the stall gate is tripped instead, and
/// the screen asks `clipboard_unresponsive()` — the same question it asks
/// on macOS — before treating an empty answer as the truth.
pub(super) fn look_mark() -> Option<u64> {
    match run_child(KIND_MARK) {
        // The child was asked and answered: there is no picture.
        ChildRead::Done(bytes) if bytes.is_empty() => None,
        ChildRead::Done(bytes) => parse_mark(&bytes),
        // No answer at all: the clipboard is left alone rather than recorded
        // as empty, so a picture that is there is not forgotten.
        ChildRead::Failed | ChildRead::TimedOut => None,
    }
}

/// The clipboard's text, if it holds any.
///
/// Read through the same child as the picture, and for the same reason: the
/// direct read waits for the owner, and on Linux that wait is up to four
/// seconds on the thread that draws the screen.
pub(super) fn read_text() -> Option<String> {
    match run_child(KIND_TEXT) {
        ChildRead::Done(bytes) => parse_text(&bytes),
        _ => None,
    }
}

/// Run the reading child and take what it left on its standard output.
///
/// A child that could not answer pauses the road it was on: the look's own
/// gate after a look, the shared gate after a paste.
/// The gates that pause a read, and which road each belongs to.
struct Gates<'a> {
    /// A paste could not read: the owner is not answering.
    shared: &'a super::StallGate,
    /// A look could not read.
    own: &'a super::StallGate,
}

fn run_child(kind: &str) -> ChildRead {
    let gates = Gates {
        shared: &CLIPBOARD_STALL,
        own: &LOOK_STALL,
    };
    run_child_with(kind, &gates, spawn_helper)
}

/// Read the clipboard in a child, unless a gate says the road is closed.
///
/// The gates and the spawning are separate so that the **sequence** can be
/// judged without a clipboard: what matters is that a look which could not
/// read leaves the paste's road open — the defect this shape exists to
/// prevent, and one a helper-only criterion cannot see, because the helper
/// never reads a gate.
fn run_child_with(
    kind: &str,
    gates: &Gates<'_>,
    spawn: impl FnOnce(&str) -> ChildRead,
) -> ChildRead {
    let now = Instant::now();
    // An owner that did not answer one read will not answer the next either:
    // the clipboard is left alone for a while rather than asked again at once.
    if paused_for(kind, gates.shared, gates.own, now) {
        return ChildRead::Failed;
    }
    match spawn(kind) {
        ChildRead::Done(bytes) => ChildRead::Done(bytes),
        // The child could not read the clipboard: it exited non-zero (the
        // owner hung, or the display was gone). That is "could not read", not
        // "there is no picture" — so the gate for this road is tripped, and
        // the screen's own `clipboard_unresponsive()` then says so. Without
        // this the picture that was there would be forgotten and offered
        // again as new once the clipboard answers.
        //
        // The gate is the one for the road that was taken: a look that could
        // not read must not shut the door on the paste that follows it. On a
        // session with no X11 bridge the look fails every time — there is no
        // focus-free road to look along — and if it shared the paste's gate
        // it would close the one road that does work, the `wl-paste` fallback
        // an explicit paste takes.
        ChildRead::Failed => {
            trip_gate(kind, gates);
            ChildRead::Failed
        }
        ChildRead::TimedOut => {
            trip_gate(kind, gates);
            ChildRead::TimedOut
        }
    }
}

/// Start the helper that reads the clipboard.
fn spawn_helper(kind: &str) -> ChildRead {
    let Some(exe) = std::env::current_exe().ok() else {
        return ChildRead::Failed;
    };
    let mut command = Command::new(exe);
    command.env(CLIPBOARD_HELPER_ENV, kind);
    // Its own group, so a kill meant for the child reaches what it started —
    // `wl-paste`'s window included — and reaches nothing else.
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    super::read_child_with_limit(command, read_limit())
}

/// Whether a road of reading is paused.
///
/// The look has two gates: the shared one (a paste that could not read means
/// the owner is not answering) and its own (a look that could not read). The
/// paste has only the shared one.
///
/// The look's own gate must not pause the paste's road. On a session with no
/// X11 bridge the look fails every time — there is no focus-free road to look
/// along — so a shared gate would close the one road that does work: the
/// `wl-paste` fallback an explicit paste takes.
///
/// Pure, over the two gates it reads, so that the boundary can be judged
/// without a clipboard and without touching the process-wide ones.
fn paused_for(kind: &str, shared: &super::StallGate, own: &super::StallGate, now: Instant) -> bool {
    if kind == KIND_MARK {
        shared.holding(now) || own.holding(now)
    } else {
        shared.holding(now)
    }
}

/// Pause the road a failed read was on.
///
/// The look has its own gate, the paste the shared one — the same two gates
/// macOS keeps (`ImageMarks.stalled` and `CLIPBOARD_STALL`).
fn trip_gate(kind: &str, gates: &Gates<'_>) {
    if kind == KIND_MARK {
        gates.own.trip(Instant::now());
    } else {
        gates.shared.trip(Instant::now());
    }
}

/// What the child's side found.
pub(super) enum Served {
    /// It wrote a frame; the answer is on its standard output.
    Wrote,
    /// It looked, and there was no picture it could carry.
    Empty,
    /// It could not read any clipboard at all: not the same as empty, so the
    /// parent does not record a previously seen picture as gone.
    Unreadable,
}

/// The child's side: find the picture and write what was asked for.
///
/// Writing nothing and returning [`Served::Empty`] is the ordinary "no
/// picture" answer at success; [`Served::Unreadable`] makes the helper exit
/// non-zero, which is how the parent tells "could not look" from "no picture".
pub(super) fn serve(kind: &str) -> Served {
    // The text is a different road: it is not a picture, so the picture
    // search would answer "no picture" for it and the text would never be
    // read at all.
    if kind == KIND_TEXT {
        let mut out = std::io::stdout().lock();
        let text = match x11_text() {
            TextLook::Text(text) => TextLook::Text(text),
            // The X11 bridge is not there (a Wayland session without
            // XWayland): the core protocol needs a window to take focus, and
            // `wl-paste` is what raises one. That is allowed here and only
            // here — this is an explicit paste, never the background look, so
            // the window cannot start the focus loop.
            TextLook::Failed | TextLook::Unavailable => wl_paste_text(),
            TextLook::Empty => TextLook::Empty,
        };
        let TextLook::Text(text) = text else {
            // "The clipboard holds no text" is an answer; "the clipboard did
            // not answer" is a failure, and the parent must hear which.
            return match text {
                TextLook::Failed | TextLook::Unavailable => Served::Unreadable,
                _ => Served::Empty,
            };
        };
        if out.write_all(FRAME_TEXT).is_err() || out.write_all(text.as_bytes()).is_err() {
            return Served::Empty;
        }
        let _ = out.flush();
        return Served::Wrote;
    }
    let explicit_paste = kind == KIND_IMAGE;
    let bytes = match find_bytes(explicit_paste) {
        Found::Bytes(bytes) => bytes,
        Found::Empty => return Served::Empty,
        Found::Unreadable => return Served::Unreadable,
    };
    let mut out = std::io::stdout().lock();
    match kind {
        KIND_IMAGE => {
            let Some((media_type, data)) =
                atomcode_capabilities::image_normalize::clipboard_image(&bytes)
            else {
                return Served::Empty;
            };
            if out.write_all(FRAME_IMAGE).is_err()
                || out
                    .write_all(&(media_type.len() as u32).to_le_bytes())
                    .is_err()
                || out.write_all(media_type.as_bytes()).is_err()
                || out.write_all(&data).is_err()
            {
                return Served::Empty;
            }
        }
        KIND_MARK => {
            // The name was a claim; the magic says whether these bytes are a
            // picture at all.
            if !atomcode_capabilities::image_normalize::looks_like_image(&bytes) {
                return Served::Empty;
            }
            let mark = bytes_fingerprint(&bytes);
            if out.write_all(FRAME_MARK).is_err() || out.write_all(&mark.to_le_bytes()).is_err() {
                return Served::Empty;
            }
        }
        _ => return Served::Empty,
    }
    let _ = out.flush();
    Served::Wrote
}

/// A fingerprint of a picture's bytes.
///
/// Enough to tell "a new picture arrived" from "the same one is still there",
/// without carrying the picture itself. The bytes are sampled rather than
/// hashed whole, so a look at a large screenshot costs a couple of kilobytes
/// of hashing rather than a pass over the whole picture.
///
/// The bytes are the picture's own, so two owners that keep the same picture
/// under different names still give the same fingerprint.
fn bytes_fingerprint(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    const SAMPLES: usize = 16;
    const WINDOW: usize = 128;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.len().hash(&mut hasher);
    if bytes.len() <= SAMPLES * WINDOW {
        bytes.hash(&mut hasher);
    } else {
        let step = (bytes.len() - WINDOW) / (SAMPLES - 1);
        for i in 0..SAMPLES {
            let at = i * step;
            bytes.get(at..at + WINDOW).hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The backends, in the order they are worth trying.
///
/// `wl-paste` is only for an explicit paste and only when the X11 bridge is
/// absent altogether. On a Wayland session without any data-control protocol
/// (GNOME) `wl-paste` opens a window to take focus, and the screen reading
/// the clipboard when the terminal gets focus back would make that a loop of
/// windows — each one flashing and taking focus again. So a background look
/// never raises a window, and "the X11 bridge answered, and there is no
/// picture" is an answer rather than a reason to try the next road.
fn find_bytes(explicit_paste: bool) -> Found {
    let deadline = Instant::now() + fetch_limit();
    match x11_bytes(deadline) {
        X11Look::Bytes(bytes) => Found::Bytes(bytes),
        X11Look::Empty => Found::Empty,
        // The bridge answered, but the reading failed — the owner hung, or
        // the connection broke. That is not "the clipboard holds no picture",
        // and treating it as such would forget a picture already seen.
        // An explicit paste may still try the other road; a background look
        // must not (it would raise a window).
        //
        // The fallback gets a **fresh** budget: the X11 road may have spent
        // the whole one, and a fallback with nothing left would answer
        // "could not read" without ever asking.
        X11Look::Failed if explicit_paste => wl_paste_bytes(fresh_deadline()),
        X11Look::Failed => Found::Unreadable,
        // No X11 bridge at all (no display to connect to).
        X11Look::Unavailable if explicit_paste => wl_paste_bytes(fresh_deadline()),
        X11Look::Unavailable => Found::Unreadable,
    }
}

/// A deadline of its own, for a road that is tried after another one.
fn fresh_deadline() -> Instant {
    Instant::now() + fetch_limit()
}

/// What looking for the picture found.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    /// The clipboard's picture bytes.
    Bytes(Vec<u8>),
    /// The clipboard was read and holds no picture.
    Empty,
    /// No clipboard could be read at all.
    Unreadable,
}

/// What the X11 bridge answered.
enum X11Look {
    /// The picture's bytes.
    Bytes(Vec<u8>),
    /// The bridge is there, and the clipboard holds no picture.
    Empty,
    /// The bridge is there, but the reading failed: the owner hung, or the
    /// connection broke. Not the same as holding nothing.
    Failed,
    /// No X11 bridge at all (no display to connect to).
    Unavailable,
}

/// The X11 selection, which is focus-free through XWayland.
///
/// This is the path that works on GNOME's Wayland session today: XWayland
/// bridges the X11 `CLIPBOARD` selection onto the Wayland clipboard, and the
/// owner's bytes arrive unchanged — including a BMP payload advertised under
/// `image/png`, which is exactly the case the byte-level decode exists for.
fn x11_bytes(deadline: Instant) -> X11Look {
    use x11_clipboard::Clipboard;

    let Ok(clipboard) = Clipboard::new() else {
        return X11Look::Unavailable;
    };
    let selection = clipboard.setter.atoms.clipboard;
    let property = clipboard.setter.atoms.property;
    // A target the owner does not keep is not a failure: it answers with
    // nothing and the next flavour is tried. A target it keeps but never
    // answers for IS a failure — the owner hung.
    let mut saw_failure = false;
    // Running out of budget is not the same as an empty clipboard: the
    // remaining types were never asked. Answering "nothing there" would
    // forget a picture that is still on the clipboard.
    let mut out_of_budget = false;

    for mime in PREFERRED_TYPES {
        // The whole chain shares one budget: a target the owner refuses
        // costs nothing, and one it never answers for costs what is left.
        let left = deadline.saturating_duration_since(Instant::now());
        if left == Duration::ZERO {
            out_of_budget = true;
            break;
        }
        let Ok(target) = clipboard.getter.get_atom(mime) else {
            continue;
        };
        let bytes = match clipboard.load(selection, target, property, left) {
            Ok(bytes) => bytes,
            Err(error) => {
                // A timeout is the owner not answering; the other errors are
                // the connection breaking. Both mean "could not read", and
                // neither means "the clipboard is empty".
                saw_failure = true;
                tracing::debug!(mime, ?error, "clipboard selection read failed");
                continue;
            }
        };
        if atomcode_capabilities::image_normalize::looks_like_image(&bytes) {
            return X11Look::Bytes(bytes);
        }
    }
    if saw_failure || out_of_budget {
        return X11Look::Failed;
    }
    X11Look::Empty
}

/// `wl-paste`, which raises a window to take focus.
///
/// On a compositor without the X11 bridge the core protocol is focus-bound,
/// and `wl-paste` is what bridges that: it takes focus, reads the selection
/// and disappears. That window may flash, which is why this is only reached
/// by an explicit paste and not by the background look.
/// The picture, read through `wl-paste`.
///
/// The types are asked for **first**, and only a type the clipboard actually
/// offers is asked for again as bytes. That ordering is the point: `wl-paste`
/// waits for a type that is not there — it does not answer "no such type" —
/// so asking for `image/png` on a clipboard that holds only text waits out
/// the whole bound. And a clipboard that holds only text is the ordinary case,
/// not a failure: treating it as one would close the shared gate and take the
/// text of the same Ctrl+V with it.
fn wl_paste_bytes(deadline: Instant) -> Found {
    let ask = |mime: &str, limit: Duration| {
        run_helper("wl-paste", &["--no-newline", "--type", mime], limit)
    };
    match wl_paste_types(deadline) {
        Some(offered) => wl_paste_bytes_with(deadline, |_| Some(offered), ask),
        // The types could not be read, so the clipboard is not answering.
        // Asking for picture types one by one would not help: `wl-paste`
        // waits for a type the clipboard does not have, so every one of them
        // would wait out the budget and the answer would be the same — only
        // slower, and the budget the decode needs spent.
        None => Found::Unreadable,
    }
}

/// The picture, over the types the clipboard offers.
///
/// The two steps are separate so that the distinction can be judged without
/// a Wayland session: "the clipboard holds no picture" and "the clipboard
/// could not be read" are different facts, and only the second one is a
/// failure worth reporting.
fn wl_paste_bytes_with(
    deadline: Instant,
    types: impl FnOnce(Instant) -> Option<Vec<String>>,
    ask: impl Fn(&str, Duration) -> Option<Vec<u8>>,
) -> Found {
    let Some(offered) = types(deadline) else {
        // The types could not be read: the clipboard is not answering.
        return Found::Unreadable;
    };
    // A type that was offered and then not handed over is a failure — but
    // the other offered types are still worth asking for, so the failure is
    // remembered rather than returned at once.
    let mut failed = false;
    for mime in PREFERRED_TYPES {
        if !offered.iter().any(|offered| offered == mime) {
            continue;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left == Duration::ZERO {
            // Out of budget: the remaining types were never asked, so this is
            // not "the clipboard holds no picture".
            return Found::Unreadable;
        }
        match ask(mime, left) {
            Some(bytes) => {
                if atomcode_capabilities::image_normalize::looks_like_image(&bytes) {
                    return Found::Bytes(bytes);
                }
            }
            None => failed = true,
        }
    }
    if failed {
        // The clipboard said it had a picture and did not hand it over.
        Found::Unreadable
    } else {
        // The clipboard answered, and it holds no picture.
        Found::Empty
    }
}

/// The types the Wayland clipboard offers.
///
/// The list of names, never the contents: it says what the clipboard has
/// without asking for it, so a clipboard that holds only text is answered at
/// once instead of once per image type.
fn wl_paste_types(deadline: Instant) -> Option<Vec<String>> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left == Duration::ZERO {
        return None;
    }
    let bytes = run_helper("wl-paste", &["--list-types"], left)?;
    let text = String::from_utf8(bytes).ok()?;
    Some(
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// The clipboard's text, read through the X11 selection.
///
/// The same selection the picture comes from, so no window is needed and no
/// focus is stolen: the text a Qt or GTK application put there is there under
/// the usual `UTF8_STRING` name.
///
/// Distinguishes "there is no text" from "the owner never answered", because
/// the paste path says one thing in each case.
fn x11_text() -> TextLook {
    use x11_clipboard::Clipboard;

    let Ok(clipboard) = Clipboard::new() else {
        return TextLook::Unavailable;
    };
    let selection = clipboard.setter.atoms.clipboard;
    let property = clipboard.setter.atoms.property;
    let deadline = Instant::now() + fetch_limit();
    let mut saw_failure = false;
    for (target, latin1) in [
        (&clipboard.setter.atoms.utf8_string, false),
        // X11's `STRING` target is ISO Latin-1 by its own definition, so its
        // bytes are not UTF-8 and must not be read as if they were.
        (&clipboard.setter.atoms.string, true),
    ] {
        let left = deadline.saturating_duration_since(Instant::now());
        if left == Duration::ZERO {
            // Out of budget: the other target was never asked, so this is
            // not "the clipboard holds no text".
            return TextLook::Failed;
        }
        let bytes = match clipboard.load(selection, *target, property, left) {
            Ok(bytes) => bytes,
            Err(error) => {
                saw_failure = true;
                tracing::debug!(?error, "clipboard text read failed");
                continue;
            }
        };
        if bytes.is_empty() {
            continue;
        }
        let text = if latin1 {
            // Every byte is a character in Latin-1, which is what the target
            // promises.
            bytes.iter().map(|&byte| byte as char).collect::<String>()
        } else {
            // A UTF-8 target that does not hold UTF-8 is a broken promise;
            // the other target may still answer.
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            text
        };
        if !text.is_empty() {
            return TextLook::Text(text);
        }
    }
    if saw_failure {
        TextLook::Failed
    } else {
        TextLook::Empty
    }
}

/// What the clipboard's text turned out to be.
enum TextLook {
    /// The text itself.
    Text(String),
    /// The clipboard was read and holds no text.
    Empty,
    /// The owner did not answer.
    Failed,
    /// No X11 bridge at all.
    Unavailable,
}

/// The clipboard's text, read through `wl-paste`.
///
/// The same shape as the picture's: the types are asked for first, and only
/// a type the clipboard actually offers is asked for again as bytes.
/// `wl-paste` waits for a type that is not there, so asking for text on a
/// clipboard that holds only a picture would wait out the whole bound.
///
/// The fallback for a Wayland session with no X11 bridge at all: the core
/// protocol is focus-bound, and `wl-paste` raises a window to take it. That
/// window may flash, which is why only an explicit paste reaches this — the
/// background look must never raise one.
fn wl_paste_text() -> TextLook {
    // One deadline for the whole road: the types and the bytes share it, so
    // the two steps cannot add up to more than the parent's bound allows.
    let deadline = Instant::now() + fetch_limit();
    let Some(offered) = wl_paste_types(deadline) else {
        // The types could not be read: the clipboard is not answering.
        return TextLook::Failed;
    };
    let mut failed = false;
    for mime in TEXT_TYPES {
        if !offered.iter().any(|offered| offered == mime) {
            continue;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left == Duration::ZERO {
            // Out of budget: the remaining types were never asked, so this is
            // not "the clipboard holds no text".
            return TextLook::Failed;
        }
        match run_helper("wl-paste", &["--no-newline", "--type", mime], left) {
            Some(bytes) => {
                if let Ok(text) = String::from_utf8(bytes) {
                    if !text.is_empty() {
                        return TextLook::Text(text);
                    }
                }
            }
            // The clipboard said it has this type and then did not hand it
            // over: a failure, not an absence — but the other offered types
            // are still worth asking for.
            None => failed = true,
        }
    }
    if failed {
        TextLook::Failed
    } else {
        // The clipboard answered, and it holds no text.
        TextLook::Empty
    }
}

/// Run a helper for its standard output, giving up — and killing it — after
/// `limit`.
///
/// The helper stays in **this** process's group rather than leading one of
/// its own: the group that has to die with it is the one the parent kills
/// when the read gives up, and a helper that left that group would outlive
/// it — a `wl-paste` window still open, still holding the clipboard the next
/// read is about to ask for.
fn run_helper(bin: &str, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    let mut command = Command::new(bin);
    command.args(args);
    match super::read_child_with_limit(command, limit) {
        ChildRead::Done(bytes) => Some(bytes),
        ChildRead::Failed | ChildRead::TimedOut => None,
    }
}

/// Read what a child wrote, and nothing else.
///
/// The frame carries its own magic and its own lengths, so a child that died
/// half-way through — or a program that answered instead of it — is ignored
/// rather than believed.
fn parse_picture(bytes: &[u8]) -> Option<Picture> {
    if bytes.get(..6) != Some(&FRAME_IMAGE[..]) {
        return None;
    }
    let len = u32::from_le_bytes(bytes.get(6..10)?.try_into().ok()?) as usize;
    let rest = bytes.get(10..)?;
    let media_type = rest.get(..len)?;
    let data = rest.get(len..)?.to_vec();
    let media_type = String::from_utf8(media_type.to_vec()).ok()?;
    // The picture has to look like a picture: the frame says what it is, but
    // the bytes inside it are what the model will be shown.
    if !atomcode_capabilities::image_normalize::looks_like_image(&data) {
        return None;
    }
    Some(Picture { media_type, data })
}

/// Read the fingerprint a child wrote.
fn parse_mark(bytes: &[u8]) -> Option<u64> {
    if bytes.get(..6) != Some(&FRAME_MARK[..]) {
        return None;
    }
    if bytes.len() != 14 {
        return None;
    }
    Some(u64::from_le_bytes(bytes.get(6..14)?.try_into().ok()?))
}

/// Read the text a child wrote.
fn parse_text(bytes: &[u8]) -> Option<String> {
    if bytes.get(..6) != Some(&FRAME_TEXT[..]) {
        return None;
    }
    let text = String::from_utf8(bytes.get(6..)?.to_vec()).ok()?;
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::{
        bytes_fingerprint, parse_mark, parse_picture, parse_text, FRAME_IMAGE, FRAME_MARK,
        FRAME_TEXT,
    };

    #[test]
    fn the_picture_frame_is_read_and_a_foreign_one_is_ignored() {
        let mut frame = FRAME_IMAGE.to_vec();
        frame.extend_from_slice(&5u32.to_le_bytes());
        frame.extend_from_slice(b"image");
        frame.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let picture = parse_picture(&frame).expect("a picture frame");
        assert_eq!(picture.media_type, "image");
        assert_eq!(picture.data, b"\x89PNG\r\n\x1a\n".to_vec());

        // A frame that is not ours is not read at all.
        assert!(parse_picture(b"not a frame").is_none());
        // A frame that says more than it carries is refused.
        let mut short = FRAME_IMAGE.to_vec();
        short.extend_from_slice(&99u32.to_le_bytes());
        short.extend_from_slice(b"image");
        assert!(parse_picture(&short).is_none());
        // A frame whose picture is not a picture is refused.
        let mut not_picture = FRAME_IMAGE.to_vec();
        not_picture.extend_from_slice(&5u32.to_le_bytes());
        not_picture.extend_from_slice(b"image");
        not_picture.extend_from_slice(b"junk");
        assert!(parse_picture(&not_picture).is_none());
    }

    #[test]
    fn the_mark_frame_is_read_and_a_foreign_one_is_ignored() {
        let mut frame = FRAME_MARK.to_vec();
        frame.extend_from_slice(&0x1234_5678_9abc_def0u64.to_le_bytes());
        assert_eq!(parse_mark(&frame), Some(0x1234_5678_9abc_def0));
        assert!(parse_mark(b"not a frame").is_none());
        // Trailing bytes mean the frame is not what it claims.
        let mut extra = FRAME_MARK.to_vec();
        extra.extend_from_slice(&7u64.to_le_bytes());
        extra.push(0);
        assert!(parse_mark(&extra).is_none());
    }

    #[test]
    fn the_text_frame_is_read_and_a_foreign_one_is_ignored() {
        let mut frame = FRAME_TEXT.to_vec();
        frame.extend_from_slice("复制来的".as_bytes());
        assert_eq!(parse_text(&frame).as_deref(), Some("复制来的"));
        assert!(parse_text(b"not a frame").is_none());
        // An empty clipboard is not a text.
        assert!(parse_text(FRAME_TEXT).is_none());
    }

    #[test]
    fn the_same_bytes_give_the_same_fingerprint_and_other_bytes_do_not() {
        let mut a = Vec::new();
        for _ in 0..4096 {
            a.push(7u8);
        }
        let mut b = a.clone();
        // Inside the first sampled window (the fingerprint samples sixteen
        // evenly spread windows rather than hashing the whole picture).
        b[100] = 9;
        assert_eq!(bytes_fingerprint(&a), bytes_fingerprint(&a));
        assert_ne!(bytes_fingerprint(&a), bytes_fingerprint(&b));
        assert_ne!(bytes_fingerprint(&a), bytes_fingerprint(b"other"));
    }

    /// A look that could not read must not close the door on the paste that
    /// follows it.
    ///
    /// On a session with no X11 bridge the look fails every time — there is
    /// no focus-free road to look along — so if the look shared the paste's
    /// gate it would shut the only road that does work: the `wl-paste`
    /// fallback an explicit paste takes. The picture would then never be
    /// pasteable on such a machine, and the look would keep re-opening the
    /// door on itself.
    ///
    /// Judged on the pure rule, over gates of its own: the process-wide ones
    /// belong to the whole test binary, and a criterion that tripped them
    /// would change what every other test sees.
    #[test]
    fn a_look_that_could_not_read_does_not_close_the_pastes_road() {
        use super::{paused_for, KIND_IMAGE, KIND_MARK};
        use crate::surface::StallGate;
        use std::time::Instant;

        let shared = StallGate::new();
        let own = StallGate::new();
        let at = Instant::now();
        // The look's own gate tripped.
        own.trip(at);
        assert!(
            paused_for(KIND_MARK, &shared, &own, at),
            "the look pauses its own road"
        );
        assert!(
            !paused_for(KIND_IMAGE, &shared, &own, at),
            "the paste's road stays open"
        );
    }

    /// A paste that could not read pauses the shared gate: an owner that did
    /// not answer one paste will not answer the next either.
    #[test]
    fn a_paste_that_could_not_read_pauses_the_shared_gate() {
        use super::{paused_for, KIND_IMAGE, KIND_MARK};
        use crate::surface::StallGate;
        use std::time::Instant;

        let shared = StallGate::new();
        let own = StallGate::new();
        let at = Instant::now();
        // The shared gate tripped.
        shared.trip(at);
        assert!(
            paused_for(KIND_IMAGE, &shared, &own, at),
            "the paste's road is paused"
        );
        assert!(
            paused_for(KIND_MARK, &shared, &own, at),
            "and the look's road is paused with it"
        );
    }

    /// A read of a forwarded display gets a longer bound.
    ///
    /// A picture of a few megabytes crosses the network before it is read, and
    /// the outer budget in `x11_forward` is ten seconds for exactly that
    /// reason. An inner bound of four seconds would kill the read while the
    /// answer was still on its way, and the paste would say "no picture" for
    /// a picture that was there.
    #[test]
    fn a_forwarded_display_gets_a_longer_bound_than_a_local_one() {
        use super::bounds_for;

        let (local_read, local_fetch) = bounds_for(false);
        let (forwarded_read, forwarded_fetch) = bounds_for(true);
        assert!(
            forwarded_read > local_read,
            "the read bound {forwarded_read:?} must outlast the local {local_read:?}"
        );
        assert!(
            forwarded_fetch > local_fetch,
            "the fetch bound {forwarded_fetch:?} must outlast the local {local_fetch:?}"
        );
        // And both must stay inside the outer budget, or the inner read would
        // be killed while the outer one is still waiting.
        assert!(
            forwarded_read <= std::time::Duration::from_secs(10),
            "the inner bound must fit inside the outer one"
        );
    }

    /// A clipboard that holds only text is not a clipboard that could not be
    /// read.
    ///
    /// `wl-paste` waits for a type that is not there — it does not answer "no
    /// such type" — so asking for `image/png` on a text-only clipboard waits
    /// out the whole bound. Reading that as "the clipboard could not be read"
    /// closes the shared gate, and the text of the same Ctrl+V is then refused
    /// as well: the person pastes text and gets 「剪贴板无响应」.
    ///
    /// So the types are asked for first, and only a type the clipboard offers
    /// is asked for as bytes. A text-only clipboard is answered at once, and
    /// the answer is "no picture", not a failure.
    #[test]
    fn a_clipboard_that_holds_only_text_is_not_a_clipboard_that_could_not_be_read() {
        use super::{wl_paste_bytes_with, Found};

        let offered = vec!["text/plain;charset=utf-8".to_string()];
        let found = wl_paste_bytes_with(
            std::time::Instant::now() + std::time::Duration::from_secs(1),
            |_| Some(offered.clone()),
            |mime, _| panic!("no type was offered, yet {mime} was asked for as bytes"),
        );
        assert_eq!(
            found,
            Found::Empty,
            "a text-only clipboard holds no picture — and it answered"
        );
    }

    /// A clipboard that offers a picture type is asked for it as bytes, and
    /// the picture comes back.
    #[test]
    fn a_picture_the_clipboard_offers_is_asked_for_and_read() {
        use super::{wl_paste_bytes_with, Found};

        let offered = vec!["image/png".to_string()];
        let found = wl_paste_bytes_with(
            std::time::Instant::now() + std::time::Duration::from_secs(1),
            |_| Some(offered.clone()),
            |mime, _| {
                assert_eq!(mime, "image/png");
                // A PNG's magic, so it reads as a picture.
                Some(b"\x89PNG\r\n\x1a\n".to_vec())
            },
        );
        match found {
            Found::Bytes(bytes) => assert_eq!(bytes, b"\x89PNG\r\n\x1a\n".to_vec()),
            _ => panic!("the picture was not read"),
        }
    }

    /// A clipboard that says it has a picture type and then does not hand it
    /// over is a failure, not an absence: the person is told the clipboard
    /// did not answer rather than that there was no picture.
    #[test]
    fn a_clipboard_that_offers_a_picture_and_does_not_hand_it_over_is_a_failure() {
        use super::{wl_paste_bytes_with, Found};

        let offered = vec!["image/png".to_string()];
        let found = wl_paste_bytes_with(
            std::time::Instant::now() + std::time::Duration::from_secs(1),
            |_| Some(offered.clone()),
            |_, _| None,
        );
        assert_eq!(found, Found::Unreadable);
    }

    /// One type failing does not end the asking.
    ///
    /// The clipboard says it has two picture types and hands over only the
    /// second. A reader that stopped at the first failure would answer "could
    /// not read" and lose the picture that was right there.
    #[test]
    fn a_type_that_fails_does_not_end_the_asking() {
        use super::{wl_paste_bytes_with, Found};

        let offered = vec!["image/png".to_string(), "image/bmp".to_string()];
        // The asking is handed a plain `Fn`, so what it asked for is recorded
        // through a cell rather than by mutating a captured variable.
        let asked: std::cell::RefCell<Vec<String>> = std::cell::RefCell::new(Vec::new());
        let found = wl_paste_bytes_with(
            std::time::Instant::now() + std::time::Duration::from_secs(1),
            |_| Some(offered.clone()),
            |mime, _| {
                asked.borrow_mut().push(mime.to_string());
                if mime == "image/png" {
                    // The first type does not come over.
                    None
                } else {
                    // A BMP file header, so it reads as a picture: the magic
                    // alone ("BM") is not enough — two bytes say "BM" and
                    // nothing more.
                    let mut bmp = b"BM".to_vec();
                    bmp.extend_from_slice(&[0u8; 12]);
                    bmp.extend_from_slice(&[0u8; 40]); // the info header
                    Some(bmp)
                }
            },
        );
        assert_eq!(
            *asked.borrow(),
            vec!["image/png".to_string(), "image/bmp".to_string()]
        );
        assert!(
            matches!(found, Found::Bytes(_)),
            "the picture the second type held was found"
        );
    }

    /// The defect this criterion exists for, in the shape it actually had.
    ///
    /// A **look** that could not read, followed by an **explicit paste**. On
    /// a session with no X11 bridge the look fails every time; if the look
    /// and the paste shared one gate, the look would close the paste's road
    /// and the paste would never be attempted at all — so the `wl-paste`
    /// fallback, the only road on such a machine, would never be taken.
    ///
    /// Judged on the parent process's own sequence, because that is where the
    /// gate is read: a criterion that runs the helper on its own never reads
    /// a gate and cannot see this at all.
    #[test]
    fn a_look_that_failed_does_not_stop_the_paste_that_follows_it() {
        use super::{run_child_with, ChildRead, Gates, KIND_IMAGE, KIND_MARK};
        use crate::surface::StallGate;

        let shared = StallGate::new();
        let own = StallGate::new();
        let gates = Gates {
            shared: &shared,
            own: &own,
        };

        // The look: the child could not read.
        let look = run_child_with(KIND_MARK, &gates, |_| ChildRead::Failed);
        assert_eq!(look, ChildRead::Failed);
        assert!(
            own.holding(std::time::Instant::now()),
            "the look's own road is paused"
        );

        // The paste that follows: it must still be attempted.
        let mut spawned = false;
        let paste = run_child_with(KIND_IMAGE, &gates, |_| {
            spawned = true;
            ChildRead::Done(Vec::new())
        });
        assert!(spawned, "the paste was attempted after a failed look");
        assert_eq!(paste, ChildRead::Done(Vec::new()));
    }

    /// The reverse: a **paste** that could not read pauses the shared gate,
    /// so the next read of any kind is not sent to wait out the same limit
    /// again — an owner that did not answer once will not answer the next
    /// either.
    #[test]
    fn a_paste_that_failed_stops_the_next_read_of_any_kind() {
        use super::{run_child_with, ChildRead, Gates, KIND_IMAGE, KIND_MARK};
        use crate::surface::StallGate;

        let shared = StallGate::new();
        let own = StallGate::new();
        let gates = Gates {
            shared: &shared,
            own: &own,
        };

        let paste = run_child_with(KIND_IMAGE, &gates, |_| ChildRead::Failed);
        assert_eq!(paste, ChildRead::Failed);

        let mut spawned = false;
        let next = run_child_with(KIND_MARK, &gates, |_| {
            spawned = true;
            ChildRead::Done(Vec::new())
        });
        assert!(!spawned, "the next read was not attempted");
        assert_eq!(next, ChildRead::Failed);
    }
}
