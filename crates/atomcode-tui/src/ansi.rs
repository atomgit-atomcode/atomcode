//! Turning a [`Frame`] into bytes a terminal understands.
//!
//! Kept apart from the surface so the same encoder feeds both the real terminal
//! and the test that reads those bytes back through a terminal emulator. If the
//! encoder and the assertion shared no code the test would prove nothing about
//! what ships; if they shared *all* of it the test would prove nothing at all.
//! The split is: this produces bytes, and the oracle interprets them by the
//! terminal's rules rather than by ours.

use std::fmt::Write as _;

use crate::frame::{Color, Frame, Line, Style};

/// Move the cursor home and clear the whole display.
///
/// **Not used per frame.** A full-display erase is the wrong tool for a
/// repaint: it costs a terminal-wide invalidation, and on emulators that keep
/// scrollback for the alternate screen — iTerm2 does, by default — repeating it
/// nine times a second churns that scrollback, which is what a person sees as
/// the screen drifting upward and the scrollbar never sitting still. Rows are
/// erased one at a time instead, with [`ERASE_LINE`], which cannot scroll and
/// cannot reach the scrollback. Kept public for a caller that really does want
/// the screen gone.
pub const CLEAR: &str = "\x1b[H\x1b[2J";
/// Erase from the cursor to the right edge of its row.
pub const ERASE_LINE: &str = "\x1b[K";
/// Enter the alternate screen, turn auto-wrap **off**, and hide the cursor.
///
/// Auto-wrap off is the load-bearing part. With it on, a single cell of
/// over-draw on the bottom row wraps, and a wrap on the bottom row scrolls the
/// whole screen — permanently, since the next frame is painted one row higher
/// than the last. Our width arithmetic can be one column out for reasons no
/// amount of care here removes (a terminal set to render East Asian *ambiguous*
/// characters double-width, a font substituting a wider glyph, a control
/// character arriving inside tool output), so the failure mode is closed off
/// rather than argued about: with wrap off, an over-wide row is truncated by
/// the terminal and the screen stays put.
///
/// Alternate scroll (DECSET 1007) is deliberately not part of this universal
/// sequence. It is enabled separately only on HarmonyOS, whose terminal keeps
/// the mouse but does not report wheel events. There both grouped and isolated
/// wheel arrows scroll; Ctrl+P/Ctrl+N recall input history. Other platforms use
/// reported mouse events (the default), or the terminal's native scrollback
/// when the mouse is handed back.
///
/// [`CaretUp`]: crate::keymap::Action::CaretUp
/// [`CaretDown`]: crate::keymap::Action::CaretDown
///
/// Bracketed paste (DECSET 2004) is the third. Without it a paste arrives as
/// keystrokes, which means the newlines in it arrive as *Enter* — a pasted
/// stack trace submits itself on its first line and types the rest into the
/// next prompt. With it the terminal wraps the text in markers and it arrives
/// as one event, which is what `Input::Paste` was always written for.
///
/// DECSCUSR selects a blinking bar for the composer in this template. On
/// HarmonyOS HiShell, which draws `5 q` with an invisible cursor, the runtime
/// helpers [`enter`] and [`transcript_back`] switch it to a steady block `2 q`.
/// Leaving the UI resets the cursor style.
///
/// The keyboard protocol is not in here: it is [`KEYS_ON`], asked for only
/// where the input reader can read what it turns on
/// (`crate::caps::wants_keyboard_protocol`).
pub const ENTER: &str = "\x1b[?1049h\x1b[?7l\x1b[?2004h\x1b[?1004h\x1b[?25l\x1b[5 q";
/// Ask the terminal to *disambiguate* keys (the keyboard protocol's flag 1).
/// Without it a terminal sends the same byte — a carriage return — for enter,
/// shift-enter and ctrl-enter, so "shift-enter inserts a newline" is not
/// something an application can implement: the modifier never arrives. With it
/// the key comes as `CSI 13;2u` and the difference is real. Terminals that do
/// not know the sequence ignore it, and `ctrl-j` is bound to the same action
/// for them.
///
/// Only where the keys it turns on can be read back: on Windows the reader is
/// the console API, which hands over a `CSI u` key as the characters it is
/// made of — VS Code (which honours the request since 1.109) put `[27u` in the
/// composer for esc and `[99;5u` for ctrl-c, and neither stopped anything.
pub const KEYS_ON: &str = "\x1b[>1u";
/// `?1004` is focus reporting: the terminal says when the window gains or loses
/// focus. It is asked for so a finished turn can tell whether anybody was
/// looking — a notification for work a person watched happen is noise, and the
/// one they needed is the one that arrived while they were elsewhere. A
/// terminal that does not know the mode ignores it and the answer stays
/// "unknown", which the notifier treats as "say it anyway".
///
/// The exact inverse of [`ENTER`] and [`KEYS_ON`]. Popping the keyboard flags
/// matters as much as leaving the alternate screen: a shell that inherits them
/// sees every key in a form it does not expect. Popped whether or not they were
/// pushed — a pop with nothing pushed changes nothing, and one that finds flags
/// left behind clears them.
pub const LEAVE: &str = "\x1b[0 q\x1b[?25h\x1b[<u\x1b[?1004l\x1b[?2004l\x1b[?7h\x1b[?1049l";
/// Off the alternate screen for `/raw`, with line wrap back on: what is
/// printed next goes where the shell left off and into the terminal's own
/// scrollback. Raw mode, bracketed paste and the keyboard flags stay, because a
/// key is still read here — it is the way back.
///
/// The keyboard flags are popped first, on the screen they were pushed on: a
/// terminal keeps one stack per screen, and [`TRANSCRIPT_BACK`]'s caller pushes
/// them again, so the depth comes out the same however the terminal treats
/// the two stacks.
pub const TRANSCRIPT_OUT: &str = "\x1b[0 q\x1b[<u\x1b[?7h\x1b[?1049l";
/// Leaving the alternate screen — the tail of [`LEAVE`], which a way out that
/// is already on the ordinary screen leaves off.
pub const ALT_SCREEN_OFF: &str = "\x1b[?1049l";
/// Back onto the alternate screen after `/raw`, cleared, line wrap off again —
/// the half of [`ENTER`] that [`TRANSCRIPT_OUT`] undid. The pointer mode is
/// said by the surface, which knows which one is in force.
pub const TRANSCRIPT_BACK: &str = "\x1b[?1049h\x1b[?7l\x1b[?25l\x1b[5 q\x1b[H\x1b[2J";
/// Ask a terminal on the alternate screen to translate wheel motion into
/// cursor keys. HarmonyOS HiShell does not report mouse events, so this is the
/// only path by which its wheel can reach the application.
pub const ALT_SCROLL_ON: &str = "\x1b[?1007h";
pub const ALT_SCROLL_OFF: &str = "\x1b[?1007l";

/// [`ENTER`] as this launch writes it: without the modes `ATOMCODE_TERM_SKIP`
/// names (see [`without_modes`]).
pub fn enter() -> String {
    composer_cursor_for(
        with_alternate_scroll(
            without_modes(ENTER, skipped_modes()),
            alternate_scroll_enabled(),
        ),
        cfg!(target_env = "ohos"),
    )
}

/// [`TRANSCRIPT_BACK`] as this launch writes it — the same modes left out, or
/// coming back from `/raw` would put back what the launch left off.
pub fn transcript_back() -> String {
    composer_cursor_for(
        with_alternate_scroll(
            without_modes(TRANSCRIPT_BACK, skipped_modes()),
            alternate_scroll_enabled(),
        ),
        cfg!(target_env = "ohos"),
    )
}

/// HarmonyOS HiShell draws `\x1b[5 q` (blinking bar) with an invisible cursor,
/// while `\x1b[2 q` (steady block) and `\x1b[0 q` (default) are both visible
/// and arrow keys still arrive as `CSI D`/`CSI C` (measured on HarmonyOS PC
/// HiShell, 2026-12-23). Use a steady block while this screen owns the cursor
/// there; `LEAVE`/`TRANSCRIPT_OUT` still hand `0 q` back to the shell. The
/// `ENTER`/`TRANSCRIPT_BACK` templates themselves stay platform-neutral.
fn composer_cursor_for(seq: String, ohos: bool) -> String {
    if ohos {
        seq.replace("\x1b[5 q", "\x1b[2 q")
    } else {
        seq
    }
}

/// Leave the retained screen for `/raw`. Turn alternate-scroll off first or a
/// terminal that applies mode 1007 globally can leak wheel-as-arrow behaviour
/// into the transcript and the shell.
pub fn transcript_out() -> String {
    format!("{ALT_SCROLL_OFF}{TRANSCRIPT_OUT}")
}

/// The modes this launch leaves out, read once: the ones `ATOMCODE_TERM_SKIP`
/// names, and none when nobody said a thing (see [`skipped_modes_for`]).
fn skipped_modes() -> &'static [String] {
    static SKIPPED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    SKIPPED.get_or_init(|| skipped_modes_for(crate::caps::term_skip_modes()))
}

/// `ATOMCODE_TERM_SKIP` as the modes to leave out: the ones it names, or none
/// when nobody said. Names are trimmed and lowercased and empty ones dropped.
///
/// HarmonyOS needs the alternate screen too: off it, HiShell consumes
/// PageUp/PageDown for its own incomplete scrollback, so no key can reach the
/// retained conversation. On it, Fn+Up/Down pages the whole conversation. The
/// trade-off is that Ctrl+V cannot read the HarmonyOS clipboard there; the
/// terminal's right-click/long-press paste still works. `ATOMCODE_TERM_SKIP=alt`
/// remains the explicit way to trade paging for the terminal's Ctrl+V paste.
fn skipped_modes_for(named: Option<std::ffi::OsString>) -> Vec<String> {
    let Some(named) = named else {
        return Vec::new();
    };
    named
        .to_string_lossy()
        .split(',')
        .map(|mode| mode.trim().to_ascii_lowercase())
        .filter(|mode| !mode.is_empty())
        .collect()
}

/// Whether this launch draws on the alternate screen.
pub fn on_alternate_screen() -> bool {
    !skipped_modes().iter().any(|mode| mode == "alt")
}

/// HarmonyOS HiShell keeps the mouse but does not report it. On its alternate
/// screen DECSET 1007 converts the wheel to arrows, which the TUI routes to its
/// retained conversation. Other terminals keep the existing mouse path.
pub fn alternate_scroll_enabled() -> bool {
    cfg!(target_env = "ohos") && on_alternate_screen()
}

fn with_alternate_scroll(mut seq: String, enabled: bool) -> String {
    if enabled {
        seq.push_str(ALT_SCROLL_ON);
    }
    seq
}

/// [`LEAVE`] as this launch has to say it. Off the alternate screen there is no
/// shell screen for the terminal to bring back, so the last frame would stay
/// where it was drawn and whatever is printed next — the resume line, a shell
/// prompt — would land on top of it: the screen is cleared first.
pub fn leave() -> String {
    leave_for_with_scroll(on_alternate_screen(), alternate_scroll_enabled())
}

/// [`leave`], with where the screen was drawn said.
pub fn leave_for(alternate: bool) -> String {
    leave_for_with_scroll(alternate, false)
}

fn leave_for_with_scroll(alternate: bool, alternate_scroll: bool) -> String {
    let prefix = if alternate_scroll { ALT_SCROLL_OFF } else { "" };
    if alternate {
        format!("{prefix}{LEAVE}")
    } else {
        format!("{prefix}{CLEAR}{LEAVE}")
    }
}

/// `seq` with the named modes taken out: `alt` (the alternate screen), `wrap`
/// (line wrap stays on), `focus` (no focus reports). Names it does not know are
/// ignored. [`LEAVE`] needs no such care: undoing a mode that was never set
/// changes nothing.
pub fn without_modes(seq: &str, skip: &[String]) -> String {
    let mut out = seq.to_string();
    for mode in skip {
        let sets = match mode.as_str() {
            "alt" => "\x1b[?1049h",
            "wrap" => "\x1b[?7l",
            "focus" => "\x1b[?1004h",
            _ => continue,
        };
        out = out.replace(sets, "");
    }
    out
}

/// Rows of the conversation as the terminal's own lines — styled, each ended
/// with a reset and `\r\n` (raw mode does not turn `\n` into a return). For
/// `/raw`, where they are printed rather than painted at a position.
pub fn transcript(lines: &[Line], width: u16, caps: crate::caps::Caps) -> String {
    let mut out = String::new();
    for line in lines {
        write_line(&mut out, line, width, caps);
        out.push_str("\x1b[0m\r\n");
    }
    out
}

/// Disable alternate-scroll arrow translation before taking the pointer, so
/// wheel reports cannot also become input-history keys. Then ask for button
/// presses with SGR
/// coordinates (1006), so columns past 223 are reportable at all.
///
/// **This takes the mouse away from the terminal**, which is a real cost, not a
/// detail: click-drag stops selecting text and starts arriving here. Every
/// terminal has a modifier that opts out of the grab for one gesture — Option
/// on iTerm2 and Terminal.app, Shift on xterm, kitty and WezTerm — and the row
/// can be turned off entirely (`config = { mouse = false }`). It is on by
/// default because a tool call that folds when clicked is worth more than a
/// selection gesture that needs a modifier.
///
/// Motion is asked for only as far as a drag needs it (1002): the pointer
/// moving *with a button held* is what a selection is. Free motion — the
/// pointer crossing cells with nothing held — is a separate switch
/// ([`MOUSE_MOTION_ON`]) because it costs a packet per cell crossed, and only
/// something that follows the pointer is worth that.
pub const MOUSE_ON: &str = "\x1b[?1007l\x1b[?1002h\x1b[?1006h";
/// Release mouse reporting, including free motion, so the pointer can be
/// handed back from any state. Alternate-scroll translation is a separate
/// terminal policy; releasing reporting does not re-enable it.
///
/// That extra term is not symmetry for its own sake. `MOUSE_MOTION_ON` is
/// turned on and off while the program runs, so "the mouse is off" can be
/// asked for at a moment when motion is still on — and a shell that inherits
/// 1003 prints a stream of escape sequences every time the pointer moves.
// Also clear inherited X10 and urxvt modes, as crossterm's DisableMouseCapture
// does. A terminal handoff must not leave a preceding program's reports active.
pub const MOUSE_OFF: &str = "\x1b[?1003l\x1b[?1006l\x1b[?1015l\x1b[?1002l\x1b[?1000l";

/// Ask the terminal to report the pointer moving with no button held (DECSET
/// 1003, "any-event" tracking).
///
/// This is the only mode that reports a plain hover, and it is the reason the
/// composer's context menu can follow the pointer instead of only answering
/// clicks. It is a switch of its own rather than part of [`MOUSE_ON`] because
/// the price is per cell: with it on, every cell the pointer crosses is an
/// event, and the pointer crosses cells all day. Whoever turns it on owes the
/// terminal [`Pointer::Buttons`] — [`MOUSE_OFF`] covers the case where that
/// debt is still outstanding when the mouse is handed back.
pub const MOUSE_MOTION_ON: &str = "\x1b[?1007l\x1b[?1003h\x1b[?1006h";

/// Which setting the terminal's mouse tracker is on.
///
/// One type because the terminal has one tracker, not three. The DECSET numbers
/// 1000/1002/1003 read like three independent flags and are not — they are three
/// settings of the same thing, and clearing any one of them clears it:
///
/// - xterm: all three reach `really_set_mousemode`, which does
///   `send_mouse_pos = enabled ? mode : MOUSE_OFF` (`charproc.c`);
/// - iTerm2: they write one `mouseMode`, and clearing writes
///   `MOUSE_REPORTING_NONE` (`sources/VT100/VT100Terminal.m`, `case 1003`);
/// - kitty: one `mouse_tracking_mode`, and clearing writes `0`;
/// - Alacritty spells it with bits but lands in the same place — setting one
///   clears the others ("Mouse protocols are mutually exclusive"), while
///   clearing removes only its own.
///
/// That is why the UI never models this as two booleans. Stopping the hover is
/// not "back to buttons": it is "no mouse at all" unless the buttons are asked
/// for again. Saying which state the terminal should be *in* is the whole of
/// what this type is for, and the only state whose escape mentions `1003l` is
/// [`Pointer::Terminal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    /// The terminal has it: click-drag selects text, nothing is reported.
    Terminal,
    /// Ours, reporting presses and drags — what a click that folds a tool call
    /// needs.
    Buttons,
    /// Ours, and reporting the pointer crossing cells as well — what the
    /// composer's menu needs to light the row under the pointer.
    ButtonsAndHover,
}

impl Pointer {
    /// The escape that puts the terminal's mouse in this state.
    ///
    /// Always the whole state, never a delta. A tracker with three mutually
    /// exclusive settings cannot be moved by saying what you no longer want:
    /// `1003l` to stop the hover took button reporting with it, so the
    /// composer's menu closing handed the pointer back for the rest of the
    /// session — and the mouse key (`ctrl-o` then, `ctrl-g` now) needed two
    /// presses to return it, the first
    /// having turned off what was already off.
    pub const fn escape(self) -> &'static str {
        match self {
            Pointer::Terminal => MOUSE_OFF,
            Pointer::Buttons => MOUSE_ON,
            Pointer::ButtonsAndHover => MOUSE_MOTION_ON,
        }
    }

    /// What to write to move the terminal from `before` to here — `None` when
    /// it is already here.
    ///
    /// This is the whole of "should bytes go out": the loop asks for the menu's
    /// hover state on every iteration, and re-announcing an unchanged mouse
    /// mode every frame is a waste.
    pub fn escape_from(self, before: Pointer) -> Option<&'static str> {
        (self != before).then(|| self.escape())
    }

    /// The state the terminal should be in, from the UI's two intents.
    ///
    /// `grab` — the pointer is ours at all. `hover` — the context menu is up
    /// and following it. Hover without the grab is not a state a terminal can
    /// be in: with the pointer handed back there is nothing to report to, so it
    /// is [`Pointer::Terminal`] either way.
    pub const fn from_intents(grab: bool, hover: bool) -> Self {
        if !grab {
            Pointer::Terminal
        } else if hover {
            Pointer::ButtonsAndHover
        } else {
            Pointer::Buttons
        }
    }
}

/// Name both the window and tab/icon (OSC 0).
///
/// iTerm2 uses the icon title for its session/tab name; OSC 2 alone leaves
/// that name unchanged even when the window title carries the status dot.
///
/// Which session a window is looking at is the one thing a person needs from
/// across the room, and the terminal already has somewhere to put it: the tab
/// label and the window title. Nothing on screen is spent on it.
///
/// Control characters are dropped rather than escaped: the string is a session
/// title, which comes from a model's summary or from what somebody typed, and
/// an `\x1b` in it would end the escape early and paint the rest of the title
/// onto the screen as commands.
pub fn set_title(title: &str) -> String {
    let clean: String = title.chars().filter(|c| !c.is_control()).collect();
    format!("\x1b]0;{clean}\x07")
}

/// Ask the terminal to remember both titles (XTWINOPS 22;0), so leaving
/// can put it back. Terminals that do not know it ignore it, and then
/// [`RESTORE_TITLE`] is ignored too — the window keeps the name this session
/// gave it, which is the same thing that happened before any of this existed.
pub const SAVE_TITLE: &str = "\x1b[22;0t";
/// Put back both titles saved on the way in (XTWINOPS 23;0).
pub const RESTORE_TITLE: &str = "\x1b[23;0t";

/// Put text on the system clipboard, through the terminal (OSC 52).
///
/// The terminal is the right one to ask: it is the process that has a
/// clipboard. Shelling out to `pbcopy` would work on this machine and nowhere
/// else, and would copy to the *server's* clipboard over ssh, which is the
/// wrong one. OSC 52 crosses ssh because it is just bytes on the wire; tmux
/// drops it unless `set-clipboard on`, which is why a copy in tmux goes
/// through tmux itself first (`surface::send_to_terminal`).
///
/// iTerm2 gates this behind "Applications in terminal may access clipboard";
/// if a copy silently does nothing, that is the switch.
pub fn set_clipboard(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64(text.as_bytes()))
}

/// Just enough base64 for OSC 52 — a dependency for sixty characters of table
/// lookup would be a dependency to audit, update and explain.
fn base64(bytes: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(SET[(n >> (18 - 6 * i)) as usize & 0x3f] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
/// Begin a synchronized update (DECSET 2026): the terminal buffers everything
/// until the matching [`SYNC_END`] and shows the result in one go.
///
/// A frame is erased and redrawn in one write; without this the terminal is
/// free to present the half-drawn middle of it, which reads as flicker.
/// Terminals that do not know the mode ignore it, so it costs eight bytes.
pub const SYNC_BEGIN: &str = "\x1b[?2026h";
/// End a synchronized update. See [`SYNC_BEGIN`].
pub const SYNC_END: &str = "\x1b[?2026l";

fn write_sgr(out: &mut String, style: &Style, caps: crate::caps::Caps) -> bool {
    let mut first = true;
    let mut parameter = |value: std::fmt::Arguments<'_>| {
        if first {
            out.push_str("\x1b[");
            first = false;
        } else {
            out.push(';');
        }
        out.write_fmt(value)
            .expect("writing SGR into a String cannot fail");
    };
    if style.bold {
        parameter(format_args!("1"));
    }
    if style.italic {
        parameter(format_args!("3"));
    }
    if style.underline {
        parameter(format_args!("4"));
    }
    if style.reverse {
        parameter(format_args!("7"));
    }
    for (color, background) in [(style.fg, false), (style.bg, true)] {
        let resolved = match color {
            Some(Color::Role(role)) => crate::theme::resolve(role, caps),
            Some(Color::Ground) if background => None,
            Some(Color::Ground) => {
                Some(crate::theme::exact_colour(caps.palette.background(), caps))
            }
            Some(Color::Picture(index)) => Some(crate::theme::indexed_colour(index, caps)),
            Some(Color::Chosen(r, g, b)) => Some(crate::theme::exact_colour((r, g, b), caps)),
            other => other,
        };
        let selector = if background { 48 } else { 38 };
        match resolved {
            Some(Color::Ansi(n @ 0..=15)) if caps.colors == crate::caps::Colors::Ansi16 => {
                // Basic VT terminals need the classic SGR codes even for the first 16 slots.
                let base = if background { 40 } else { 30 };
                let code = base + n % 8 + if n >= 8 { 60 } else { 0 };
                parameter(format_args!("{code}"));
            }
            Some(Color::Ansi(n)) => parameter(format_args!("{selector};5;{n}")),
            Some(Color::Rgb(r, g, b)) => parameter(format_args!("{selector};2;{r};{g};{b}")),
            _ => {}
        }
    }
    if first {
        false
    } else {
        out.push('m');
        true
    }
}

/// Write one part's line, clipped to `width` cells.
///
/// The clipping happens **after** the text is made inert, because the two are
/// about different counts of the same cells: `\t` is zero cells to
/// [`crate::width::str_width`] and four to the terminal, so a row clipped first
/// and substituted second is a row drawn past the rect it was given. See
/// [`crate::text`] for why an inert row is not a nicety: the repaint diff skips
/// a row whose bytes did not change, so a row that reached the terminal wrong
/// is a row that stays wrong.
fn write_line(out: &mut String, line: &Line, width: u16, caps: crate::caps::Caps) {
    let mut left = width as usize;
    let surface = line
        .background
        .filter(|_| caps.cell_background)
        .map(|color| Style::new().bg(color))
        .unwrap_or_default();
    if line.background.is_some() && width > 0 {
        // ECH paints erased cells without writing padding into copied source.
        // Unlike EL it is bounded by this part's width, including in overlays.
        if caps.colors != crate::caps::Colors::None {
            write_sgr(out, &surface, caps);
        }
        write!(out, "\x1b[{width}X").expect("writing into a String cannot fail");
        if caps.colors != crate::caps::Colors::None {
            out.push_str("\x1b[0m");
        }
    }
    for span in &line.spans {
        if left == 0 {
            break;
        }
        let inert = crate::text::for_screen(&span.text);
        let clipped = crate::width::take_width(&inert, left);
        if clipped.is_empty() {
            continue;
        }
        left -= crate::width::str_width(&clipped);
        // Swap first, then measure nothing: every substitution is the same
        // number of columns, so the clipping above stays correct.
        let text = caps.text(&clipped);
        let plain = caps.colors == crate::caps::Colors::None;
        // OSC 8 wraps the run this span actually drew (after clipping), so a
        // supporting terminal makes exactly the visible text clickable and one
        // that does not ignores the sequence, leaving it merely styled. Gated
        // with the SGR gate: a terminal we send no styling to is a terminal we
        // do not hand escapes. See `docs/adr/0025`.
        //
        // The URL is REFUSED (drawn styled-but-inert) when it carries any control
        // byte: one inside the OSC 8 payload would end the escape early and inject
        // terminal commands — the same break-out `set_title` guards against, and
        // this URL is raw model text (a markdown `[x](…)` destination is not run
        // through `for_screen` the way `span.text` is). Both the open and the
        // close key off this one binding, so they can never fall out of balance.
        let hyperlink = span
            .link
            .as_deref()
            .filter(|_| !plain)
            .filter(|url| !url.bytes().any(|b| b < 0x20 || b == 0x7f));
        if let Some(url) = hyperlink {
            out.push_str("\x1b]8;;");
            out.push_str(url);
            out.push_str("\x1b\\");
        }
        // Emit inside OSC 8, in exactly the same order as the string encoder.
        let styled = !plain && write_sgr(out, &span.style.under(surface), caps);
        out.push_str(&text);
        if styled {
            out.push_str("\x1b[0m");
        }
        if hyperlink.is_some() {
            out.push_str("\x1b]8;;\x1b\\");
        }
    }
}

/// Encode a whole frame: absolute positioning per part, so a module can never
/// shift another one by miscounting its own height.
///
/// Positioning is absolute *by construction*, which is the encoder's half of
/// the containment guarantee: even a module that returns too many lines cannot
/// push its neighbour down the screen — it is clipped at its own rect.
/// Paint a frame for a terminal with these capabilities.
///
/// This is where the OS shield actually bites: glyphs the terminal cannot show
/// are swapped for ASCII of the same width, and colours it does not have are
/// dropped. Doing it here rather than at every call site is what makes the
/// layering enforceable — a module has no opportunity to forget, because it was
/// never asked.
pub fn encode_with(frame: &Frame, caps: crate::caps::Caps) -> String {
    Lines::of(frame, caps, None).full()
}

/// A frame encoded as one payload per screen row.
///
/// The unit a repaint can be skipped at. Two frames that differ only in a
/// spinner differ in exactly one row, and the other twenty-nine have nothing to
/// say — so the terminal is told about one row rather than the screen. This is
/// how every renderer that stays still under an animation works; OpenTUI (what
/// opencode paints through) diffs at the cell.
///
/// `rows[i]` is what follows `CUP(i + 1, 1)`: an erase of that row, then the
/// absolutely-positioned runs the parts put on it. Row payloads carry their own
/// row number, so comparing two frames' payloads row by row is meaningful.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    size: (u16, u16),
    rows: Vec<String>,
    /// The trailing cursor sequence — a move and a show, or just a hide.
    cursor: String,
}

impl Rows {
    /// Every row, as one write. What a first paint, or a resize, needs.
    pub fn full(&self) -> String {
        let mut out = String::with_capacity(self.rows.iter().map(String::len).sum::<usize>() + 64);
        out.push_str(SYNC_BEGIN);
        for (i, payload) in self.rows.iter().enumerate() {
            let _ = write!(out, "\x1b[{};1H", i + 1);
            out.push_str(payload);
        }
        out.push_str(&self.cursor);
        out.push_str(SYNC_END);
        out
    }

    /// Only what changed since `prev`. Empty when nothing did — and an empty
    /// write is the correct output for a screen that did not move.
    ///
    /// A different size is not a diff: the terminal reflowed the whole screen
    /// under us, so every row is repainted.
    pub fn patch_from(&self, prev: Option<&Rows>) -> String {
        let Some(prev) = prev.filter(|p| p.size == self.size) else {
            return self.full();
        };
        let changed: Vec<usize> = (0..self.rows.len())
            .filter(|&i| prev.rows.get(i) != Some(&self.rows[i]))
            .collect();
        if changed.is_empty() && prev.cursor == self.cursor {
            return String::new();
        }
        let mut out = String::with_capacity(128);
        out.push_str(SYNC_BEGIN);
        for i in changed {
            let _ = write!(out, "\x1b[{};1H", i + 1);
            out.push_str(&self.rows[i]);
        }
        // Always last: painting a row leaves the cursor wherever that row ended.
        out.push_str(&self.cursor);
        out.push_str(SYNC_END);
        out
    }
}

/// A frame's screen contents, kept so the next frame can skip the rows that
/// did not move.
///
/// [`Rows`] is what a frame encodes to; this is what a frame *is*, plus that
/// encoding, so two frames can be compared row by row before either is turned
/// into bytes. That order is the point: the expensive half of painting is
/// [`write_line`] — it escapes, clips and allocates per span — and a diff that
/// runs *after* encoding has already paid for every row it is about to skip.
/// An unchanged row here is neither encoded nor written; its previous payload
/// is carried over verbatim.
///
/// `lines[i]` keeps every part drawing into the row, with its column and width,
/// in paint order. Comparing all contributions is conservative even when a
/// later part covers an earlier one. `rows` is the result — row payloads that can be
/// given one at a time, plus the trailing cursor sequence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lines {
    lines: Vec<Vec<(u16, u16, Line)>>,
    rows: Rows,
    images: Vec<crate::terminal_image::Image>,
    graphics: crate::caps::Graphics,
}

impl Lines {
    /// Encode `frame`, reusing `prev`'s payload for every row whose drawn
    /// contents are unchanged.
    ///
    /// `prev` is ignored when it is for another size: a terminal that reflowed
    /// the screen is not a diff, and every row is encoded afresh.
    pub fn of(frame: &Frame, caps: crate::caps::Caps, prev: Option<&Lines>) -> Lines {
        let w = frame.size.w;
        let h = frame.size.h as usize;
        // Retain every positioned contribution in paint order. A scrollbar or
        // overlay may share a row with the body: comparing only the last part
        // hides changes in the rest of the row. Include columns and clipping
        // widths so moving an unchanged part also invalidates its payload.
        let mut lines: Vec<Vec<(u16, u16, Line)>> = vec![Vec::new(); h];
        for part in &frame.parts {
            for (dy, line) in part.lines.iter().enumerate() {
                if dy >= part.rect.h as usize {
                    break;
                }
                if let Some(slot) = lines.get_mut(part.rect.y as usize + dy) {
                    slot.push((part.rect.x, part.rect.w, line.clone()));
                }
            }
        }
        let prev = prev.filter(|p| p.rows.size == (w, frame.size.h));
        let dirty: Vec<bool> = (0..h)
            .map(|i| prev.is_none_or(|p| p.lines.get(i) != lines.get(i)))
            .collect();
        let mut payloads: Vec<String> = (0..h)
            .map(|i| match prev {
                Some(p) if !dirty[i] => p.rows.rows[i].clone(),
                _ => {
                    #[cfg(test)]
                    ROWS_ENCODED.with(|n| n.set(n.get() + 1));
                    String::from(ERASE_LINE)
                }
            })
            .collect();
        // Only the rows that moved are drawn, and only into their own payload:
        // the erasure and the absolute positioning each of them needs is the
        // same work `encode_rows` does for all of them.
        for part in &frame.parts {
            for (dy, line) in part.lines.iter().enumerate() {
                if dy >= part.rect.h as usize {
                    break;
                }
                let row = part.rect.y as usize + dy;
                if row >= h || !dirty[row] {
                    continue;
                }
                let col = part.rect.x as usize + 1;
                let _ = write!(payloads[row], "\x1b[{};{col}H", row + 1);
                write_line(&mut payloads[row], line, part.rect.w, caps);
            }
        }
        let cursor = match frame.cursor {
            Some((x, y)) => format!("\x1b[{};{}H\x1b[?25h", y + 1, x + 1),
            None => "\x1b[?25l".to_string(),
        };
        Lines {
            images: if crate::terminal_image::supported(caps.graphics) {
                crate::terminal_image::all_visible(frame)
            } else {
                Vec::new()
            },
            graphics: caps.graphics,
            lines,
            rows: Rows {
                size: (w, frame.size.h),
                rows: payloads,
                cursor,
            },
        }
    }

    /// Every row, as one write. A first paint, or a resize.
    pub fn full(&self) -> String {
        self.patch_from(None)
    }

    /// Images are redrawn only when their placement or underlying rows change.
    /// Erase old image rows even when their text payload happened to stay blank.
    pub fn patch_from(&self, prev: Option<&Lines>) -> String {
        let image_changed = prev.is_none_or(|p| {
            p.images != self.images || p.graphics != self.graphics || p.rows.size != self.rows.size
        });
        let erase_old = image_changed && prev.is_some_and(|p| !p.images.is_empty());
        let text = if erase_old {
            self.rows.full()
        } else {
            self.rows.patch_from(prev.map(|p| &p.rows))
        };
        // Each picture on its own: text streaming under the attachment preview
        // repaints the preview, not the mascot at the top of the screen too.
        let dirty: Vec<bool> = self
            .images
            .iter()
            .map(|image| {
                image_changed
                    || prev.is_none_or(|p| {
                        (image.rect.y..image.rect.bottom()).any(|row| {
                            self.rows.rows.get(row as usize) != p.rows.rows.get(row as usize)
                        })
                    })
            })
            .collect();
        let cleanup = if image_changed {
            crate::terminal_image::delete(prev.map_or(self.graphics, |p| p.graphics))
        } else {
            String::new()
        };
        if text.is_empty() && !dirty.contains(&true) && cleanup.is_empty() {
            return String::new();
        }
        let text = text.strip_prefix(SYNC_BEGIN).unwrap_or(&text);
        let text = text.strip_suffix(SYNC_END).unwrap_or(text);
        let mut out = String::from(SYNC_BEGIN);
        out.push_str(&cleanup);
        out.push_str(text);
        for (slot, image) in self.images.iter().enumerate() {
            if dirty[slot] {
                out.push_str(&crate::terminal_image::draw(image, self.graphics, slot));
            }
        }
        out.push_str(SYNC_END);
        out
    }
}

#[cfg(test)]
thread_local! {
    /// Rows encoded on this thread, ever. Test-only, so a test can assert that
    /// an unchanged frame encodes none of them — the property this whole type
    /// exists for, and one that equality of output cannot show, because
    /// re-encoding an unchanged row would produce the same bytes.
    ///
    /// Per thread, because encoding is synchronous on the caller's thread and
    /// every other test that draws a frame encodes rows too: a process-wide
    /// count let those land between a test's reset and its read.
    static ROWS_ENCODED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Rows this thread has encoded. See `ROWS_ENCODED`.
#[cfg(test)]
pub(crate) fn rows_encoded() -> usize {
    ROWS_ENCODED.with(std::cell::Cell::get)
}

/// Start this thread's count of encoded rows again.
#[cfg(test)]
pub(crate) fn reset_rows_encoded() {
    ROWS_ENCODED.with(|n| n.set(0));
}

/// Encode a frame row by row. See [`Rows`].
pub fn encode_rows(frame: &Frame, caps: crate::caps::Caps) -> Rows {
    let h = frame.size.h as usize;
    // Erase first, draw second, one row at a time. Erasing a row cannot scroll
    // the screen and cannot reach the scrollback; erasing the display does
    // both, which is what made this screen drift. See [`CLEAR`].
    let mut rows = vec![String::from(ERASE_LINE); h];
    for part in &frame.parts {
        for (dy, line) in part.lines.iter().enumerate() {
            if dy >= part.rect.h as usize {
                break;
            }
            let row = part.rect.y as usize + dy;
            // Off the bottom is dropped rather than clamped. A terminal given a
            // row past the last one draws on the last one instead, so a module
            // that overruns would land on top of the prompt.
            let Some(buf) = rows.get_mut(row) else {
                continue;
            };
            let col = part.rect.x as usize + 1;
            let _ = write!(buf, "\x1b[{};{col}H", row + 1); // ANSI is 1-based
            write_line(buf, line, part.rect.w, caps);
        }
    }
    let cursor = match frame.cursor {
        Some((x, y)) => format!("\x1b[{};{}H\x1b[?25h", y + 1, x + 1),
        None => "\x1b[?25l".to_string(),
    };
    Rows {
        size: (frame.size.w, frame.size.h),
        rows,
        cursor,
    }
}

/// Paint for a fully capable terminal. Tests and callers that do not care.
pub fn encode(frame: &Frame) -> String {
    encode_with(frame, crate::caps::Caps::default())
}

#[cfg(test)]
mod tests {
    fn reference_sgr(style: &Style, caps: crate::caps::Caps) -> String {
        let mut parts: Vec<String> = Vec::new();
        if style.bold {
            parts.push("1".into());
        }
        if style.italic {
            parts.push("3".into());
        }
        if style.underline {
            parts.push("4".into());
        }
        if style.reverse {
            parts.push("7".into());
        }
        match style.fg {
            Some(Color::Ansi(n)) => parts.push(format!("38;5;{n}")),
            Some(Color::Rgb(r, g, b)) => parts.push(format!("38;2;{r};{g};{b}")),
            // A picture's own index: the same resolution the role path does, and the
            // only other place a colour becomes a sequence. Through the same door as
            // the resolver, so a terminal without the cube gets the nearest index it
            // really has instead of one it will map to anything.
            Some(Color::Picture(n)) => match crate::theme::indexed_colour(n, caps) {
                Color::Ansi(n) => parts.push(format!("38;5;{n}")),
                Color::Rgb(r, g, b) => parts.push(format!("38;2;{r};{g};{b}")),
                _ => {}
            },
            Some(Color::Chosen(r, g, b)) => match crate::theme::exact_colour((r, g, b), caps) {
                Color::Ansi(n) => parts.push(format!("38;5;{n}")),
                Color::Rgb(r, g, b) => parts.push(format!("38;2;{r};{g};{b}")),
                _ => {}
            },
            // The one place a role becomes a colour, against the palette that was
            // actually measured. A role with no colour means "the terminal's own
            // foreground" — the absence of an SGR, not a colour that looks like it.
            Some(Color::Role(r)) => match crate::theme::resolve(r, caps) {
                Some(Color::Ansi(n)) => parts.push(format!("38;5;{n}")),
                Some(Color::Rgb(r, g, b)) => parts.push(format!("38;2;{r};{g};{b}")),
                _ => {}
            },
            Some(Color::Ground) => {
                match crate::theme::exact_colour(caps.palette.background(), caps) {
                    Color::Ansi(n) => parts.push(format!("38;5;{n}")),
                    Color::Rgb(r, g, b) => parts.push(format!("38;2;{r};{g};{b}")),
                    _ => {}
                }
            }
            None => {}
        }
        match style.bg {
            Some(Color::Ansi(n)) => parts.push(format!("48;5;{n}")),
            Some(Color::Picture(n)) => match crate::theme::indexed_colour(n, caps) {
                Color::Ansi(n) => parts.push(format!("48;5;{n}")),
                Color::Rgb(r, g, b) => parts.push(format!("48;2;{r};{g};{b}")),
                _ => {}
            },
            Some(Color::Chosen(r, g, b)) => match crate::theme::exact_colour((r, g, b), caps) {
                Color::Ansi(n) => parts.push(format!("48;5;{n}")),
                Color::Rgb(r, g, b) => parts.push(format!("48;2;{r};{g};{b}")),
                _ => {}
            },
            Some(Color::Role(r)) => match crate::theme::resolve(r, caps) {
                Some(Color::Ansi(n)) => parts.push(format!("48;5;{n}")),
                Some(Color::Rgb(r, g, b)) => parts.push(format!("48;2;{r};{g};{b}")),
                _ => {}
            },
            Some(Color::Rgb(r, g, b)) => parts.push(format!("48;2;{r};{g};{b}")),
            // The cell's own background is what no SGR says.
            Some(Color::Ground) | None => {}
        }
        if caps.colors == crate::caps::Colors::Ansi16 {
            for part in &mut parts {
                for (prefix, base, bright) in [("38;5;", 30, 90), ("48;5;", 40, 100)] {
                    if let Some(index) =
                        part.strip_prefix(prefix).and_then(|n| n.parse::<u8>().ok())
                    {
                        match index {
                            0..=7 => *part = (base + index).to_string(),
                            8..=15 => *part = (bright + index - 8).to_string(),
                            _ => {}
                        }
                    }
                }
            }
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!("\x1b[{}m", parts.join(";"))
        }
    }

    #[test]
    fn direct_sgr_matches_reference_for_styles_and_capabilities() {
        use crate::caps::Colors;
        let colors = [
            None,
            Some(Color::Ansi(0)),
            Some(Color::Ansi(255)),
            Some(Color::Rgb(0, 128, 255)),
            Some(Color::Picture(0)),
            Some(Color::Picture(255)),
            Some(Color::Role(crate::theme::Role::Muted)),
            Some(Color::Role(crate::theme::Role::ToolName)),
            Some(Color::Ground),
        ];
        for depth in [Colors::None, Colors::Ansi16, Colors::Ansi256, Colors::True] {
            let mut caps = crate::caps::Caps::default();
            caps.colors = depth;
            for bits in 0..16 {
                for fg in colors {
                    for bg in colors {
                        let style = Style {
                            fg,
                            bg,
                            bold: bits & 1 != 0,
                            italic: bits & 2 != 0,
                            underline: bits & 4 != 0,
                            reverse: bits & 8 != 0,
                        };
                        let expected = reference_sgr(&style, caps);
                        let mut out = String::from("prefix");
                        let styled = write_sgr(&mut out, &style, caps);
                        assert_eq!(styled, !expected.is_empty());
                        assert_eq!(out, format!("prefix{expected}"), "{style:?} {depth:?}");
                    }
                }
            }
        }
    }

    /// The NAS browser terminal: `TERM` unset, no palette answered. Metadata
    /// has to arrive as the classic bright-black code that terminal draws grey,
    /// not as a 256-colour selector and not as the prose's white.
    #[test]
    fn an_unnamed_sixteen_colour_terminal_gets_classic_grey_metadata() {
        let env = |_: &str| None;
        let caps = crate::caps::Caps {
            colors: crate::caps::colors_for(&env, false),
            ..crate::caps::Caps::default()
        };
        let style = Style {
            fg: Some(Color::Role(crate::theme::Role::Muted)),
            bg: Some(Color::Ansi(1)),
            ..Style::default()
        };
        let mut out = String::new();
        assert!(write_sgr(&mut out, &style, caps));
        assert_eq!(out, "\x1b[90;41m");
    }

    #[test]
    fn a_row_surface_paints_without_printable_padding() {
        let row = Line::raw("abc").with_background(Color::role(crate::theme::Role::PanelBg));
        let mut caps = crate::caps::Caps::default();
        let painted = transcript(&[row.clone()], 8, caps);
        assert!(painted.contains("\x1b[8X"));
        assert!(!painted.contains("abc "));
        caps.colors = crate::caps::Colors::None;
        assert_eq!(transcript(&[row.clone()], 8, caps), "\x1b[8Xabc\x1b[0m\r\n");
        assert_eq!(row.plain(), "abc");
        assert_eq!(transcript(&[row], 0, caps), "\x1b[0m\r\n");
    }

    #[test]
    fn row_surfaces_inherit_onto_text_and_follow_background_capability() {
        let row = Line::raw("abc").with_background(Color::role(crate::theme::Role::PanelBg));
        let mut caps = crate::caps::Caps::default();
        let painted = transcript(&[row.clone()], 8, caps);
        assert_eq!(
            painted.matches("48;").count(),
            2,
            "surface and text both carry the background"
        );
        caps.cell_background = false;
        let plain_ground = transcript(&[row], 8, caps);
        assert!(!plain_ground.contains("48;"));
        assert!(plain_ground.contains("abc"));
    }

    #[test]
    fn a_surface_only_change_invalidates_the_cached_row() {
        let caps = crate::caps::Caps::default();
        let mut frame = Frame::new(8, 1);
        frame.place("body", Rect::sized(8, 1), vec![Line::raw("abc")]);
        let old = Lines::of(&frame, caps, None);
        frame.parts[0].lines[0].background = Some(Color::role(crate::theme::Role::PanelBg));
        let raised = Lines::of(&frame, caps, Some(&old));
        assert!(raised.patch_from(Some(&old)).contains("\x1b[8X"));
        frame.parts[0].lines[0].background = None;
        let flat = Lines::of(&frame, caps, Some(&raised));
        let patch = flat.patch_from(Some(&raised));
        assert!(!patch.is_empty(), "removing a background must also repaint");
        assert!(!patch.contains("48;"));
    }

    #[test]
    fn a_blank_source_row_still_has_its_surface() {
        let row = Line::empty().with_background(Color::role(crate::theme::Role::PanelBg));
        assert!(transcript(&[row.clone()], 12, crate::caps::Caps::default()).contains("\x1b[12X"));
        assert_eq!(row.plain(), "");
    }

    /// `ATOMCODE_TERM_SKIP` takes out exactly the modes it names, from the
    /// opening and from the way back from `/raw`, and nothing else.
    #[test]
    fn a_named_mode_is_left_out_of_what_the_screen_asks_for() {
        let skip = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(without_modes(ENTER, &[]), ENTER);
        let no_alt = without_modes(ENTER, &skip(&["alt"]));
        assert!(!no_alt.contains("?1049h") && no_alt.contains("?7l") && no_alt.contains("?2004h"));
        let no_wrap = without_modes(TRANSCRIPT_BACK, &skip(&["wrap"]));
        assert!(!no_wrap.contains("?7l") && no_wrap.contains("?1049h"));
        let no_focus = without_modes(ENTER, &skip(&["focus", "nonsense"]));
        assert!(!no_focus.contains("?1004h") && no_focus.contains("?1049h"));
    }

    /// Nothing is left out unless it is explicitly named. Off the alternate
    /// screen, the way out clears what was drawn so nothing prints over it.
    #[test]
    fn nothing_is_left_out_unless_named_and_off_screen_clears_on_exit() {
        assert!(skipped_modes_for(None).is_empty());
        for named in ["", ",", " , "] {
            assert!(skipped_modes_for(Some(named.into())).is_empty());
        }
        assert_eq!(
            skipped_modes_for(Some(" ALT , wrap ".into())),
            vec!["alt".to_string(), "wrap".to_string()]
        );
        assert_eq!(leave_for(true), LEAVE);
        let off = leave_for(false);
        assert!(off.starts_with(CLEAR) && off.ends_with(LEAVE), "{off:?}");
    }

    #[test]
    fn harmonyos_alternate_screen_turns_wheel_translation_on_and_cleans_it_up() {
        let entered = with_alternate_scroll(ENTER.to_string(), true);
        assert!(entered.ends_with(ALT_SCROLL_ON));
        let left = leave_for_with_scroll(true, true);
        assert!(left.starts_with(ALT_SCROLL_OFF) && left.ends_with(LEAVE));
        assert!(transcript_out().starts_with(ALT_SCROLL_OFF));
    }

    /// 进屏时要了焦点报告,出去时原样退回去。
    ///
    /// “刚才有没有人在看”是回合结束通知唯一的依据:人看着它做完的那一次
    /// 弹通知是噪音,而真正需要通知的那一次正是人不在的时候。不要的话,
    /// 终端一句不说,通知就只能按“不知道”处理。
    ///
    /// 退出那一半同样要钉:一个继承了焦点报告的 shell 会在每次切窗口时
    /// 收到一串它不认识的字节。
    #[test]
    fn entering_asks_for_focus_reporting_and_leaving_puts_it_back() {
        assert!(super::ENTER.contains("\x1b[?1004h"), "{:?}", super::ENTER);
        assert!(super::LEAVE.contains("\x1b[?1004l"), "{:?}", super::LEAVE);
    }

    /// A title is somebody's words — a model's summary, or what they typed —
    /// so an escape character in it must not end the escape early and paint
    /// the rest onto the screen as commands.
    #[test]
    fn a_title_cannot_carry_control_characters_out_of_its_escape() {
        use super::set_title;
        assert_eq!(set_title("fix the parser"), "\x1b]0;fix the parser\x07");
        let sneaky = set_title("a\x1b]2;b\x07c\nd");
        assert_eq!(sneaky, "\x1b]0;a]2;bcd\x07");
        assert_eq!(sneaky.matches('\x1b').count(), 1, "one escape: {sneaky:?}");
        assert_eq!(sneaky.matches('\x07').count(), 1, "one terminator");
    }

    #[test]
    fn status_titles_update_and_preserve_both_window_and_tab() {
        assert_eq!(super::set_title("🟡 Working"), "\x1b]0;🟡 Working\x07");
        assert_eq!(super::SAVE_TITLE, "\x1b[22;0t");
        assert_eq!(super::RESTORE_TITLE, "\x1b[23;0t");
    }

    use super::*;
    use crate::frame::{Rect, Span};

    #[test]
    fn a_plain_frame_positions_every_part_absolutely() {
        let mut f = Frame::new(20, 3);
        f.place("a", Rect::new(0, 0, 20, 1), vec![Line::raw("top")]);
        f.place("b", Rect::new(2, 2, 18, 1), vec![Line::raw("bottom")]);
        let s = encode(&f);
        assert!(s.starts_with(SYNC_BEGIN));
        assert!(s.contains("\x1b[1;1Htop"));
        assert!(s.contains("\x1b[3;3Hbottom"), "row 3, column 3");
    }

    #[test]
    fn a_linked_span_is_wrapped_in_an_osc_8_hyperlink() {
        let url = "https://atomgit.com/x/atomcode/issues/1565";
        let mut f = Frame::new(60, 1);
        f.place(
            "a",
            Rect::new(0, 0, 60, 1),
            vec![Line {
                spans: vec![Span::linked("issue 1565", Style::new().underline(), url)],
                background: None,
                image: None,
            }],
        );
        let s = encode(&f);
        assert!(
            s.contains(&format!("\x1b]8;;{url}\x1b\\")),
            "opens the hyperlink with the URL: {s:?}"
        );
        assert!(s.contains("\x1b]8;;\x1b\\"), "closes the hyperlink: {s:?}");
        // Opener, then the visible text, then closer — in that order.
        let open = s.find(&format!("\x1b]8;;{url}")).unwrap();
        let text = s.find("issue 1565").unwrap();
        let close = s.rfind("\x1b]8;;\x1b\\").unwrap();
        assert!(open < text && text < close, "wrong order: {s:?}");
    }

    #[test]
    fn plain_text_emits_no_hyperlink() {
        let mut f = Frame::new(20, 1);
        f.place("a", Rect::new(0, 0, 20, 1), vec![Line::raw("no link here")]);
        let s = encode(&f);
        assert!(!s.contains("\x1b]8;;"), "no OSC 8 for plain text: {s:?}");
    }

    #[test]
    fn a_link_url_with_control_bytes_is_refused_not_injected() {
        // A URL carrying a control byte (ESC/BEL) would close the OSC 8 payload
        // early and inject terminal commands. It is drawn styled-but-inert — no
        // hyperlink at all — and the injection bytes never reach the terminal.
        let mut f = Frame::new(30, 1);
        f.place(
            "a",
            Rect::new(0, 0, 30, 1),
            vec![Line {
                spans: vec![Span::linked(
                    "click",
                    Style::new().underline(),
                    "http://a\x1b]0;pwned\x07b",
                )],
                background: None,
                image: None,
            }],
        );
        let s = encode(&f);
        assert!(
            !s.contains("\x1b]8;;"),
            "no OSC 8 for a control-char URL: {s:?}"
        );
        assert!(
            !s.contains("pwned"),
            "the injection never reaches output: {s:?}"
        );
        assert!(s.contains("click"), "the label still draws");
    }

    #[test]
    fn a_frame_erases_row_by_row_and_never_the_whole_display() {
        // A full-display erase per frame is what made the screen drift on a
        // terminal that keeps scrollback for the alternate screen: nine erases
        // a second, nine chances to churn the scrollback. Row erases cannot.
        let mut f = Frame::new(20, 3);
        f.place("a", Rect::new(0, 0, 20, 1), vec![Line::raw("top")]);
        let s = encode(&f);
        assert!(!s.contains("\x1b[2J"), "no full-display erase: {s:?}");
        for row in 1..=3 {
            assert!(
                s.contains(&format!("\x1b[{row};1H{ERASE_LINE}")),
                "row {row} is not erased: {s:?}"
            );
        }
    }

    #[test]
    fn a_frame_is_one_synchronized_update() {
        // Erase and redraw are one presentation or they are flicker.
        let mut f = Frame::new(8, 2);
        f.place("a", Rect::new(0, 0, 8, 1), vec![Line::raw("hi")]);
        let s = encode(&f);
        assert!(s.starts_with(SYNC_BEGIN), "{s:?}");
        assert!(s.ends_with(SYNC_END), "{s:?}");
        assert_eq!(s.matches(SYNC_BEGIN).count(), 1);
        assert_eq!(s.matches(SYNC_END).count(), 1);
    }

    /// A first paint through the row cache is the encoder it replaced, byte for
    /// byte. The cache is an optimisation of encoding, not a second renderer:
    /// if the two ever diverge, every screen the diff considers "changed" would
    /// be compared against bytes that never came from the same place.
    #[test]
    fn a_first_paint_is_byte_for_byte_the_encoder_it_replaced() {
        let caps = crate::caps::Caps::default();
        let mut f = Frame::new(20, 4);
        f.place(
            "a",
            Rect::new(0, 0, 20, 2),
            vec![Line::raw("body"), Line::styled("more", Style::new().bold())],
        );
        f.place("b", Rect::new(3, 3, 17, 1), vec![Line::raw("status")]);
        f.cursor = Some((5, 3));
        assert_eq!(
            Lines::of(&f, caps, None).full(),
            encode_rows(&f, caps).full()
        );
    }

    /// An unchanged frame encodes no row at all — and that is a property of the
    /// encoder, not of the write.
    ///
    /// Re-encoding an unchanged row would produce the same bytes, so comparing
    /// output cannot tell "skipped" from "re-encoded"; the count can. Counting
    /// is the only way to hold the property the whole type exists for.
    #[test]
    fn an_unchanged_frame_does_not_encode_a_single_row() {
        let caps = crate::caps::Caps::default();
        let mut f = Frame::new(12, 3);
        f.place("b", Rect::new(0, 0, 12, 1), vec![Line::raw("body")]);
        f.place("s", Rect::new(0, 2, 12, 1), vec![Line::raw("status")]);
        let first = Lines::of(&f, caps, None);

        reset_rows_encoded();
        let again = Lines::of(&f, caps, Some(&first));
        assert_eq!(rows_encoded(), 0, "an identical frame re-encoded a row");
        assert!(again.patch_from(Some(&first)).is_empty());
    }

    #[test]
    fn a_stationary_scrollbar_does_not_hide_changed_body_rows() {
        let caps = crate::caps::Caps::default();
        let frame = |text: &str, x: u16| {
            let mut f = Frame::new(20, 2);
            f.place("body", Rect::new(x, 0, 18 - x, 1), vec![Line::raw(text)]);
            f.place(
                "scrollbar",
                Rect::new(19, 0, 1, 2),
                vec![Line::raw("│"), Line::raw("█")],
            );
            f
        };
        let first = Lines::of(&frame("old paragraph", 0), caps, None);
        let moved_frame = frame("new paragraph", 0);
        let next = Lines::of(&moved_frame, caps, Some(&first));
        assert_eq!(next.full(), encode_rows(&moved_frame, caps).full());
        assert!(next.patch_from(Some(&first)).contains("new paragraph"));
        let shifted_frame = frame("new paragraph", 1);
        let shifted = Lines::of(&shifted_frame, caps, Some(&next));
        assert_eq!(shifted.full(), encode_rows(&shifted_frame, caps).full());
        assert!(!shifted.patch_from(Some(&next)).is_empty());
        assert!(Lines::of(&shifted_frame, caps, Some(&shifted))
            .patch_from(Some(&shifted))
            .is_empty());
    }

    #[test]
    fn only_the_row_that_moved_is_encoded() {
        let caps = crate::caps::Caps::default();
        let mut f = Frame::new(12, 3);
        f.place("b", Rect::new(0, 0, 12, 1), vec![Line::raw("body")]);
        f.place("s", Rect::new(0, 2, 12, 1), vec![Line::raw("· thinking")]);
        let first = Lines::of(&f, caps, None);

        let mut moved = Frame::new(12, 3);
        moved.place("b", Rect::new(0, 0, 12, 1), vec![Line::raw("body")]);
        moved.place("s", Rect::new(0, 2, 12, 1), vec![Line::raw("⋯ thinking")]);
        reset_rows_encoded();
        let next = Lines::of(&moved, caps, Some(&first));
        assert_eq!(
            rows_encoded(),
            1,
            "a one-row change encoded more than that row"
        );
        let patch = next.patch_from(Some(&first));
        assert!(patch.contains("\x1b[3;1H"), "the status row: {patch:?}");
        assert!(!patch.contains("\x1b[1;1H"), "the body row did not move");
    }

    #[test]
    fn a_resize_encodes_every_row_rather_than_reusing_a_reflow() {
        let caps = crate::caps::Caps::default();
        let mut small = Frame::new(12, 3);
        small.place("b", Rect::new(0, 0, 12, 1), vec![Line::raw("body")]);
        let first = Lines::of(&small, caps, None);

        let mut big = Frame::new(12, 5);
        big.place("b", Rect::new(0, 0, 12, 1), vec![Line::raw("body")]);
        reset_rows_encoded();
        let next = Lines::of(&big, caps, Some(&first));
        assert_eq!(rows_encoded(), 5, "a reflowed screen is not a diff");
        assert_eq!(next.patch_from(Some(&first)), next.full());
    }

    #[test]
    fn a_drawn_row_can_never_move_the_cursor() {
        // The invariant, and the failure it closes: foreign text reaches a row
        // as spans, and a terminal is a state machine — one `\r` returns the
        // cursor to column 1 and the rest of the row overwrites its beginning,
        // one `\n` moves down a row (and scrolls the whole screen if it is on
        // the last one), one raw escape recolours or clears. Our width
        // arithmetic counts all three as zero cells, so the row we composed and
        // the row the terminal draws are different rows — and `patch_from`
        // skips a row whose bytes did not change, which is how that difference
        // became permanent (ctrl-l or a resize was the only way out). CRLF
        // files, `\r` progress bars, colourised diffs and tabbed source are all
        // ordinary tool output, so this is the encoder's job, not a nicety.
        let mut f = Frame::new(20, 1);
        f.place(
            "t",
            Rect::new(0, 0, 20, 1),
            vec![Line::raw("a\rb\tc\x1b[31md\n")],
        );
        let drawn = encode_rows(&f, crate::caps::Caps::default()).full();
        assert!(
            drawn.contains("\x1b[1;1H\x1b[K") && drawn.contains("ab    cd"),
            "the row as it will be drawn: {drawn:?}"
        );
        assert!(!drawn.contains('\r'), "a CR moves the cursor: {drawn:?}");
        assert!(!drawn.contains('\n'), "an LF scrolls the screen: {drawn:?}");
        assert!(
            !drawn.contains('\t'),
            "a tab is the terminal's stop: {drawn:?}"
        );
        assert!(
            !drawn.contains("[31m"),
            "an escape from a tool's output is not ours to emit: {drawn:?}"
        );
    }

    #[test]
    fn a_tab_is_clipped_as_the_cells_it_becomes() {
        // The case where "inert" and "counted" disagree, so the order of the
        // two matters: clipping first would leave a row wider than its rect.
        let mut f = Frame::new(4, 1);
        f.place("t", Rect::new(0, 0, 4, 1), vec![Line::raw("a\tb")]);
        let drawn = encode_rows(&f, crate::caps::Caps::default()).full();
        assert!(drawn.contains("a   "), "{drawn:?}");
        assert!(!drawn.contains('b'), "clipped to the cells it became");
    }

    #[test]
    fn a_module_returning_too_many_lines_is_clipped_not_allowed_to_push() {
        let mut f = Frame::new(10, 4);
        f.place(
            "greedy",
            Rect::new(0, 0, 10, 1),
            vec![Line::raw("one"), Line::raw("two"), Line::raw("three")],
        );
        f.place("after", Rect::new(0, 1, 10, 1), vec![Line::raw("safe")]);
        let s = encode(&f);
        assert!(s.contains("one"));
        assert!(!s.contains("two"), "clipped at its own rect");
        assert!(s.contains("\x1b[2;1Hsafe"), "the neighbour keeps its row");
    }

    #[test]
    fn the_clipboard_escape_is_base64_the_terminal_will_accept() {
        // Checked against the RFC 4648 vectors rather than against itself: an
        // encoder that agrees only with its own test is an encoder that ships
        // a padding bug to every terminal at once.
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64("中".as_bytes()), "5Lit");

        let seq = set_clipboard("hi");
        assert!(
            seq.starts_with("\x1b]52;c;") && seq.ends_with('\x07'),
            "{seq:?}"
        );
    }

    #[test]
    fn styling_is_always_closed() {
        let mut f = Frame::new(10, 1);
        f.place(
            "s",
            Rect::new(0, 0, 10, 1),
            vec![Line::from_spans(vec![
                Span::styled("hi", Style::new().bold()),
                Span::raw("there"),
            ])],
        );
        let s = encode(&f);
        assert_eq!(
            s.matches("\x1b[0m").count(),
            1,
            "one open, one close; the unstyled span emits nothing"
        );
        assert!(s.contains("\x1b[1mhi\x1b[0m"));
    }

    /// `/raw` steps off the alternate screen with wrapping on, and comes back
    /// cleared with wrapping off — and its lines end in `\r\n` with the style
    /// reset, because raw mode does not return the carriage and a colour left
    /// open would bleed into the next line and the shell after.
    #[test]
    fn the_transcript_steps_out_and_back_and_ends_its_lines() {
        assert!(
            LEAVE.ends_with(ALT_SCREEN_OFF),
            "an exit while away strips it"
        );
        assert!(TRANSCRIPT_OUT.contains("1049l") && TRANSCRIPT_OUT.contains("?7h"));
        assert!(TRANSCRIPT_BACK.contains("1049h") && TRANSCRIPT_BACK.contains("?7l"));
        assert!(TRANSCRIPT_OUT.contains("\x1b[0 q"));
        assert!(TRANSCRIPT_BACK.contains("\x1b[5 q"));
        let text = transcript(
            &[Line::from_spans(vec![crate::frame::Span::styled(
                "hello".to_string(),
                Style::default(),
            )])],
            80,
            crate::caps::Caps::default(),
        );
        assert!(
            text.contains("hello") && text.ends_with("\x1b[0m\r\n"),
            "{text:?}"
        );
    }

    #[test]
    fn harmonyos_composer_uses_a_visible_steady_block_cursor() {
        let ohos_enter = composer_cursor_for(ENTER.to_string(), true);
        assert!(ohos_enter.contains("\x1b[2 q") && !ohos_enter.contains("\x1b[5 q"));
        assert!(ohos_enter.contains("?25l") && ohos_enter.contains("?1049h"));

        let ohos_back = composer_cursor_for(TRANSCRIPT_BACK.to_string(), true);
        assert!(ohos_back.contains("\x1b[2 q") && !ohos_back.contains("\x1b[5 q"));

        // Non-HarmonyOS keeps the blinking bar cursor; shell gets `0 q` back on exit.
        assert_eq!(composer_cursor_for(ENTER.to_string(), false), ENTER);
        assert_eq!(
            composer_cursor_for(TRANSCRIPT_BACK.to_string(), false),
            TRANSCRIPT_BACK
        );
        assert!(LEAVE.contains("\x1b[0 q") && TRANSCRIPT_OUT.contains("\x1b[0 q"));

        // Pin the public entry wiring (`cfg!(target_env = "ohos")`), not just the
        // private helper, so a dropped wrapper in either entry fails this test.
        for seq in [enter(), transcript_back()] {
            if cfg!(target_env = "ohos") {
                assert!(
                    seq.contains("\x1b[2 q") && !seq.contains("\x1b[5 q"),
                    "{seq:?}"
                );
            } else {
                assert!(seq.contains("\x1b[5 q"), "{seq:?}");
            }
        }
    }

    #[test]
    fn leave_is_the_exact_inverse_of_enter() {
        // A UI that leaves a shell in the alternate screen is worse than no UI.
        assert!(ENTER.contains("1049h") && LEAVE.contains("1049l"));
        assert!(ENTER.contains("25l") && LEAVE.contains("25h"));
        assert!(ENTER.contains("\x1b[5 q") && LEAVE.contains("\x1b[0 q"));
        // Auto-wrap: off while we own the screen, back on when we hand it
        // back. Leaving a shell with wrap off is as rude as leaving it in raw
        // mode — every long command line would overwrite its own last column.
        assert!(ENTER.contains("?7l") && LEAVE.contains("?7h"));
        // Alternate scroll (1007) is platform-specific and therefore stays out
        // of the universal constants. HarmonyOS adds/removes it through the
        // helpers tested separately above.
        assert!(!ENTER.contains("1007") && !LEAVE.contains("1007"));
        // Bracketed paste, likewise — and leaving it on would make every
        // subsequent shell paste arrive wrapped in markers it does not expect.
        assert!(ENTER.contains("?2004h") && LEAVE.contains("?2004l"));
        // The keyboard protocol is pushed and popped, not just pushed: a shell
        // that inherits it sees every key in a form it does not expect.
        assert!(KEYS_ON == "\x1b[>1u" && LEAVE.contains("[<u"));
        assert!(
            !ENTER.contains("[>1u"),
            "asked for apart, where it can be read"
        );
        // Mouse reporting is separate because it is optional, but it has the
        // same obligation: a shell left reporting the pointer prints garbage
        // on every click.
        // 1002, not 1000: motion *while a button is held* is what a drag is,
        // and without it a selection cannot be followed. 1003 — every cell the
        // pointer crosses, held or not — is the expensive one, and is asked for
        // by the one thing that follows the pointer rather than left on.
        assert!(MOUSE_ON.contains("?1002h") && MOUSE_OFF.contains("?1002l"));
        assert!(
            !MOUSE_ON.contains("?1003"),
            "free motion comes on only for the thing that follows the pointer"
        );
        for owned in [MOUSE_ON, MOUSE_MOTION_ON] {
            assert!(
                owned.starts_with(ALT_SCROLL_OFF),
                "stop wheel-to-arrow translation before taking the mouse"
            );
            assert!(
                owned.contains("?1006h"),
                "every captured state requests SGR reports"
            );
        }
        // One tracker, three settings, and each state names its own escape —
        // never a delta. This is the pair that matters: stopping the hover is
        // `Pointer::Buttons`, whose escape asks for button reporting outright,
        // because `1003l` alone clears the tracker instead of lowering it.
        assert_eq!(Pointer::Terminal.escape(), MOUSE_OFF);
        assert_eq!(Pointer::Buttons.escape(), MOUSE_ON);
        assert_eq!(Pointer::ButtonsAndHover.escape(), MOUSE_MOTION_ON);
        assert!(
            Pointer::ButtonsAndHover.escape().contains("?1003h"),
            "the hover is the only state that reports motion"
        );
        assert!(
            !Pointer::Buttons.escape().contains("?1003"),
            "and the button state must not ask for motion"
        );
        // Leaving the hover while the pointer is still ours asks for the
        // buttons back. Sending `1003l` here is the bug that cost two presses of
        // the mouse key (`ctrl-g` now), and this is where it would come back.
        assert_eq!(
            Pointer::Buttons.escape_from(Pointer::ButtonsAndHover),
            Some(MOUSE_ON)
        );
        assert!(Pointer::Buttons.escape().contains("?1002h"));
        // Nothing goes out when the state is already right: the loop asks for
        // the menu's state on every iteration.
        assert_eq!(Pointer::Buttons.escape_from(Pointer::Buttons), None);
        assert_eq!(
            Pointer::Terminal.escape_from(Pointer::Buttons),
            Some(MOUSE_OFF)
        );
        // Hover without the grab is not a state a terminal can be in — with the
        // pointer handed back there is nothing to report to.
        assert_eq!(Pointer::from_intents(false, true), Pointer::Terminal);
        assert_eq!(Pointer::from_intents(false, false), Pointer::Terminal);
        assert_eq!(Pointer::from_intents(true, false), Pointer::Buttons);
        assert_eq!(Pointer::from_intents(true, true), Pointer::ButtonsAndHover);
        // Handing the mouse back has to take free motion with it, whichever
        // order the two were asked for in: a shell left in 1003 gets an event
        // per cell and prints it.
        assert!(
            MOUSE_OFF.contains("?1003l"),
            "the pointer cannot be handed back while still reporting free motion"
        );
        assert!(MOUSE_ON.contains("?1006h") && MOUSE_OFF.contains("?1006l"));
        for mode in [1000, 1002, 1003, 1006, 1015] {
            assert!(
                MOUSE_OFF.contains(&format!("\x1b[?{mode}l")),
                "inherited mode {mode} survived handoff"
            );
        }
    }
}
